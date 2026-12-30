use super::{
    clipboard::{DataOffer, ReceiveData, SourceData},
    drag::{DragToken, performed_action},
};
use crate::linux::transfer::TRANSFER_TIMEOUT;
use gpui::{NativeDragAction, NativeDragEvent, NativeDragPhase};
use std::{collections::VecDeque, sync::atomic::Ordering, time::Duration};
use wayland_backend::client::ObjectId;
use wayland_client::{Proxy, protocol::wl_data_source};

/// Post-drop grace window before reclaiming a `wl_data_source` whose target never sends
/// `dnd_finished` or `cancelled` (e.g., an XWayland/Qt5 target that fails to consume the drop).
///
/// Set to 2x `TRANSFER_TIMEOUT` (4s total against the 2s per-transfer write deadline) so
/// compliant Wayland drop targets keep full headroom for post-drop `wl_data_offer::receive`
/// and `wl_data_offer::finish`, while wedged targets are still destroyed and flushed even
/// without a subsequent drag.
pub(crate) const EXTERNAL_DRAG_FINISH_TIMEOUT: Duration = TRANSFER_TIMEOUT.saturating_mul(2);

/// Defensive upper bound on concurrent post-drop finishing sources.
pub(crate) const MAX_FINISHING_DRAGS: usize = 8;

pub(crate) trait DragDataSource {
    type Id: Eq;

    fn source_id(&self) -> Self::Id;
    fn has_active_sends(&self) -> bool;
    fn cancel_sends(&self);
    fn destroy_source(&self);
}

impl DragDataSource for wl_data_source::WlDataSource {
    type Id = ObjectId;

    fn source_id(&self) -> ObjectId {
        self.id()
    }

    fn has_active_sends(&self) -> bool {
        self.data::<SourceData>()
            .is_some_and(SourceData::has_active_sends)
    }

    fn cancel_sends(&self) {
        if let Some(source) = self.data::<SourceData>() {
            source.cancel.store(true, Ordering::Release);
        }
    }

    fn destroy_source(&self) {
        self.destroy();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragSourceEvent {
    Action(Option<NativeDragAction>),
    DropPerformed,
    Finished,
    Cancelled,
}

pub(crate) struct ActiveExternalDrag<Source, Icon, Window> {
    pub source: Source,
    pub token: DragToken,
    pub icon: Option<Icon>,
    pub window: Window,
    pub source_id: u64,
    pub start_serial: u32,
    pub action: Option<NativeDragAction>,
    // Actions this source offered, so a drop without a compositor action event can still name it.
    pub offered: Vec<NativeDragAction>,
}

struct FinishingExternalDrag<Source, Window, TimerToken> {
    id: u64,
    source: Source,
    window: Window,
    // Set only when `FileDropEvent::Ended` was deferred for an active intra-window own drop.
    pending_ended: bool,
    source_id: u64,
    action: Option<NativeDragAction>,
    offered: Vec<NativeDragAction>,
    timer: Option<TimerToken>,
}

pub(crate) struct DragEffects<Icon, Window, TimerToken> {
    pub events: Vec<NativeDragEvent>,
    pub retired_icons: Vec<Icon>,
    pub cancel_timers: Vec<TimerToken>,
    pub ended_windows: Vec<Window>,
    pub flush_connection: bool,
    pub schedule_finish_timer: Option<u64>,
}

impl<Icon, Window, TimerToken> Default for DragEffects<Icon, Window, TimerToken> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            retired_icons: Vec::new(),
            cancel_timers: Vec::new(),
            ended_windows: Vec::new(),
            flush_connection: false,
            schedule_finish_timer: None,
        }
    }
}

pub(crate) struct ExternalDragManager<Source, Icon, Window, TimerToken> {
    active: Option<ActiveExternalDrag<Source, Icon, Window>>,
    finishing: VecDeque<FinishingExternalDrag<Source, Window, TimerToken>>,
    next_finish_id: u64,
    max_finishing: usize,
}

impl<Source, Icon, Window, TimerToken> Default
    for ExternalDragManager<Source, Icon, Window, TimerToken>
{
    fn default() -> Self {
        Self::new(MAX_FINISHING_DRAGS)
    }
}

impl<Source, Icon, Window, TimerToken> ExternalDragManager<Source, Icon, Window, TimerToken> {
    pub fn new(max_finishing: usize) -> Self {
        Self {
            active: None,
            finishing: VecDeque::new(),
            next_finish_id: 0,
            max_finishing: max_finishing.max(1),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    #[cfg(test)]
    pub fn finishing_len(&self) -> usize {
        self.finishing.len()
    }

    pub fn active_window(&self) -> Option<&Window> {
        self.active.as_ref().map(|drag| &drag.window)
    }

    pub fn active_icon_mut(&mut self) -> Option<&mut Icon> {
        self.active.as_mut().and_then(|drag| drag.icon.as_mut())
    }

    pub fn own_offer<T: ReceiveData>(&self, offer: &DataOffer<T>) -> bool {
        self.active
            .as_ref()
            .is_some_and(|drag| drag.token.names(offer))
    }

    pub fn set_active(&mut self, drag: ActiveExternalDrag<Source, Icon, Window>) {
        debug_assert!(self.active.is_none());
        self.active = Some(drag);
    }

    pub fn set_finish_timer(&mut self, finish_id: u64, token: TimerToken) -> Option<TimerToken> {
        let Some(entry) = self
            .finishing
            .iter_mut()
            .find(|entry| entry.id == finish_id)
        else {
            return Some(token);
        };
        entry.timer.replace(token)
    }

    fn allocate_finish_id(&mut self) -> u64 {
        self.next_finish_id = self.next_finish_id.wrapping_add(1);
        self.next_finish_id
    }
}

impl<Source: DragDataSource, Icon, Window: Clone, TimerToken>
    ExternalDragManager<Source, Icon, Window, TimerToken>
{
    /// Retires and destroys idle post-drop finishing sources before starting a new native drag.
    ///
    /// Finishing sources with an actively draining `wl_data_source::Event::Send` are kept alive
    /// under their existing finish timer and write deadline so a quick follow-up drag cannot
    /// truncate a compliant transfer mid-stream. Any deferred `pending_ended` on a kept entry is
    /// cleared so it can never emit a stale `FileDropEvent::Ended` onto the replacement drag.
    ///
    /// Does not emit `FileDropEvent::Ended`: the new drag's `begin_drag` already cleared
    /// `platform_owned_drag`, and dispatching a stale `Ended` would cancel the new drag.
    pub fn retire_finishing_for_new_drag(&mut self) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();
        let mut remaining = VecDeque::with_capacity(self.finishing.len());
        while let Some(mut entry) = self.finishing.pop_front() {
            if entry.source.has_active_sends() {
                entry.pending_ended = false;
                remaining.push_back(entry);
            } else {
                Self::terminate_finishing_entry(
                    entry,
                    NativeDragPhase::Cancelled,
                    false,
                    &mut effects,
                );
            }
        }
        self.finishing = remaining;
        effects
    }

    pub fn on_source_event(
        &mut self,
        source_id: &Source::Id,
        event: DragSourceEvent,
        defer_ended_for_source_window: bool,
    ) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();

        if self
            .active
            .as_ref()
            .is_some_and(|drag| drag.source.source_id() == *source_id)
        {
            match event {
                DragSourceEvent::Action(action) => {
                    let drag = self.active.as_mut().unwrap();
                    drag.action = action;
                    effects.events.push(NativeDragEvent {
                        source_id: drag.source_id,
                        action: drag.action,
                        phase: NativeDragPhase::Action,
                    });
                }
                DragSourceEvent::DropPerformed => {
                    let mut drag = self.active.take().unwrap();
                    drag.token.dropped = true;
                    drag.action = performed_action(drag.action, &drag.offered);
                    effects.events.push(NativeDragEvent {
                        source_id: drag.source_id,
                        action: drag.action,
                        phase: NativeDragPhase::Dropped,
                    });
                    if let Some(icon) = drag.icon.take() {
                        effects.retired_icons.push(icon);
                    }
                    if !defer_ended_for_source_window {
                        effects.ended_windows.push(drag.window.clone());
                    }
                    while self.finishing.len() >= self.max_finishing {
                        if let Some(oldest) = self.finishing.pop_front() {
                            Self::terminate_finishing_entry(
                                oldest,
                                NativeDragPhase::Cancelled,
                                true,
                                &mut effects,
                            );
                        }
                    }
                    let finish_id = self.allocate_finish_id();
                    self.finishing.push_back(FinishingExternalDrag {
                        id: finish_id,
                        source: drag.source,
                        window: drag.window,
                        pending_ended: defer_ended_for_source_window,
                        source_id: drag.source_id,
                        action: drag.action,
                        offered: drag.offered,
                        timer: None,
                    });
                    effects.schedule_finish_timer = Some(finish_id);
                }
                DragSourceEvent::Finished => {
                    let mut drag = self.active.take().unwrap();
                    drag.token.dropped = true;
                    drag.action = performed_action(drag.action, &drag.offered);
                    Self::terminate_active_drag(
                        drag,
                        NativeDragPhase::Finished,
                        true,
                        &mut effects,
                    );
                }
                DragSourceEvent::Cancelled => {
                    let drag = self.active.take().unwrap();
                    Self::terminate_active_drag(
                        drag,
                        NativeDragPhase::Cancelled,
                        true,
                        &mut effects,
                    );
                }
            }
            return effects;
        }

        let Some(index) = self
            .finishing
            .iter()
            .position(|entry| entry.source.source_id() == *source_id)
        else {
            return effects;
        };

        match event {
            DragSourceEvent::Action(action) => {
                let entry = &mut self.finishing[index];
                entry.action = action;
                effects.events.push(NativeDragEvent {
                    source_id: entry.source_id,
                    action: entry.action,
                    phase: NativeDragPhase::Action,
                });
            }
            DragSourceEvent::DropPerformed => {}
            DragSourceEvent::Finished => {
                let mut entry = self.finishing.remove(index).unwrap();
                entry.action = performed_action(entry.action, &entry.offered);
                let send_ended = self.active.is_none();
                Self::terminate_finishing_entry(
                    entry,
                    NativeDragPhase::Finished,
                    send_ended,
                    &mut effects,
                );
            }
            DragSourceEvent::Cancelled => {
                let entry = self.finishing.remove(index).unwrap();
                let send_ended = self.active.is_none();
                Self::terminate_finishing_entry(
                    entry,
                    NativeDragPhase::Cancelled,
                    send_ended,
                    &mut effects,
                );
            }
        }
        effects
    }

    /// Expires a finishing drag whose bounded finish timer elapsed without `DndFinished` or
    /// `Cancelled`. Always reports `NativeDragPhase::Cancelled` (never `Finished`).
    pub fn expire_finishing(&mut self, finish_id: u64) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();
        let Some(index) = self
            .finishing
            .iter()
            .position(|entry| entry.id == finish_id)
        else {
            return effects;
        };
        let mut entry = self.finishing.remove(index).unwrap();
        // The timer callback returns `TimeoutAction::Drop`, so calloop removes it itself.
        entry.timer.take();
        let send_ended = self.active.is_none();
        Self::terminate_finishing_entry(
            entry,
            NativeDragPhase::Cancelled,
            send_ended,
            &mut effects,
        );
        effects
    }

    /// Recovers from silent compositor grab loss when `wl_pointer::Enter` returns to a window
    /// while an active drag has neither dropped nor been cancelled.
    pub fn on_pointer_enter(&mut self) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();
        if let Some(drag) = self.active.take() {
            Self::terminate_active_drag(drag, NativeDragPhase::Cancelled, true, &mut effects);
        }
        effects
    }

    /// Recovers from silent compositor grab loss when a fresh `wl_pointer::Button { Pressed }`
    /// arrives with a new serial, proving no compositor drag grab is active.
    pub fn on_pointer_button_pressed(
        &mut self,
        serial: u32,
    ) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();
        if self
            .active
            .as_ref()
            .is_some_and(|drag| drag.start_serial != serial)
        {
            let drag = self.active.take().unwrap();
            Self::terminate_active_drag(drag, NativeDragPhase::Cancelled, true, &mut effects);
        }
        effects
    }

    pub fn cancel_for_window(
        &mut self,
        matches_window: impl Fn(&Window) -> bool,
    ) -> (bool, DragEffects<Icon, Window, TimerToken>) {
        let mut effects = DragEffects::default();
        let mut cancelled = false;
        let mut pushed_ended = false;

        if self
            .active
            .as_ref()
            .is_some_and(|drag| matches_window(&drag.window))
        {
            let drag = self.active.take().unwrap();
            Self::terminate_active_drag(drag, NativeDragPhase::Cancelled, true, &mut effects);
            cancelled = true;
            pushed_ended = true;
        }

        let mut remaining = VecDeque::with_capacity(self.finishing.len());
        while let Some(entry) = self.finishing.pop_front() {
            if matches_window(&entry.window) {
                let send_ended = !pushed_ended && entry.pending_ended;
                Self::terminate_finishing_entry(
                    entry,
                    NativeDragPhase::Cancelled,
                    send_ended,
                    &mut effects,
                );
                if send_ended {
                    pushed_ended = true;
                }
                cancelled = true;
            } else {
                remaining.push_back(entry);
            }
        }
        self.finishing = remaining;

        (cancelled, effects)
    }

    pub fn drop_window(
        &mut self,
        matches_window: impl Fn(&Window) -> bool,
    ) -> DragEffects<Icon, Window, TimerToken> {
        let mut effects = DragEffects::default();

        if self
            .active
            .as_ref()
            .is_some_and(|drag| matches_window(&drag.window))
        {
            let drag = self.active.take().unwrap();
            Self::terminate_active_drag(drag, NativeDragPhase::Cancelled, false, &mut effects);
        }

        let mut remaining = VecDeque::with_capacity(self.finishing.len());
        while let Some(entry) = self.finishing.pop_front() {
            if matches_window(&entry.window) {
                Self::terminate_finishing_entry(
                    entry,
                    NativeDragPhase::Cancelled,
                    false,
                    &mut effects,
                );
            } else {
                remaining.push_back(entry);
            }
        }
        self.finishing = remaining;

        effects
    }

    /// Tears down all active and finishing drag state during connection shutdown without
    /// emitting application callbacks.
    pub fn shutdown(&mut self) -> (Vec<Icon>, Vec<TimerToken>, bool) {
        let mut icons = Vec::new();
        let mut timers = Vec::new();
        let mut destroyed_any = false;

        if let Some(mut drag) = self.active.take() {
            drag.source.cancel_sends();
            drag.source.destroy_source();
            destroyed_any = true;
            if let Some(icon) = drag.icon.take() {
                icons.push(icon);
            }
        }

        while let Some(mut entry) = self.finishing.pop_front() {
            if let Some(timer) = entry.timer.take() {
                timers.push(timer);
            }
            entry.source.cancel_sends();
            entry.source.destroy_source();
            destroyed_any = true;
        }

        (icons, timers, destroyed_any)
    }

    fn terminate_active_drag(
        mut drag: ActiveExternalDrag<Source, Icon, Window>,
        phase: NativeDragPhase,
        send_ended: bool,
        effects: &mut DragEffects<Icon, Window, TimerToken>,
    ) {
        effects.events.push(NativeDragEvent {
            source_id: drag.source_id,
            action: drag.action,
            phase,
        });
        if let Some(icon) = drag.icon.take() {
            effects.retired_icons.push(icon);
        }
        drag.source.cancel_sends();
        drag.source.destroy_source();
        effects.flush_connection = true;
        if send_ended {
            effects.ended_windows.push(drag.window);
        }
    }

    fn terminate_finishing_entry(
        mut entry: FinishingExternalDrag<Source, Window, TimerToken>,
        phase: NativeDragPhase,
        allow_pending_ended: bool,
        effects: &mut DragEffects<Icon, Window, TimerToken>,
    ) {
        effects.events.push(NativeDragEvent {
            source_id: entry.source_id,
            action: entry.action,
            phase,
        });
        if let Some(timer) = entry.timer.take() {
            effects.cancel_timers.push(timer);
        }
        entry.source.cancel_sends();
        entry.source.destroy_source();
        effects.flush_connection = true;
        if allow_pending_ended && entry.pending_ended {
            effects.ended_windows.push(entry.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone)]
    struct FakeSource {
        id: u32,
        active_sends: Rc<Cell<usize>>,
        cancelled: Rc<Cell<usize>>,
        destroyed: Rc<Cell<usize>>,
    }

    impl FakeSource {
        fn new(id: u32) -> Self {
            Self {
                id,
                active_sends: Rc::new(Cell::new(0)),
                cancelled: Rc::new(Cell::new(0)),
                destroyed: Rc::new(Cell::new(0)),
            }
        }

        fn set_active_sends(&self, count: usize) {
            self.active_sends.set(count);
        }

        fn cancel_count(&self) -> usize {
            self.cancelled.get()
        }

        fn destroy_count(&self) -> usize {
            self.destroyed.get()
        }
    }

    impl DragDataSource for FakeSource {
        type Id = u32;

        fn source_id(&self) -> u32 {
            self.id
        }

        fn has_active_sends(&self) -> bool {
            self.active_sends.get() > 0
        }

        fn cancel_sends(&self) {
            self.cancelled.set(self.cancelled.get() + 1);
        }

        fn destroy_source(&self) {
            self.destroyed.set(self.destroyed.get() + 1);
        }
    }

    fn active_drag(
        source: FakeSource,
        window: u32,
        source_id: u64,
        start_serial: u32,
        offered: Vec<NativeDragAction>,
    ) -> ActiveExternalDrag<FakeSource, u32, u32> {
        ActiveExternalDrag {
            source,
            token: DragToken::new(),
            icon: Some(window * 100),
            window,
            source_id,
            start_serial,
            action: None,
            offered,
        }
    }

    #[test]
    fn normal_drop_keeps_source_until_finished_and_emits_ended_once() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let src = FakeSource::new(1);
        mgr.set_active(active_drag(
            src.clone(),
            10,
            42,
            7,
            vec![NativeDragAction::Copy],
        ));

        let drop_fx = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, false);
        assert!(!mgr.is_active());
        assert_eq!(mgr.finishing_len(), 1);
        assert_eq!(src.cancel_count(), 0);
        assert_eq!(src.destroy_count(), 0);
        assert_eq!(drop_fx.retired_icons, vec![1000]);
        assert_eq!(drop_fx.ended_windows, vec![10]);
        assert_eq!(
            drop_fx.events,
            vec![NativeDragEvent {
                source_id: 42,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Dropped,
            }]
        );
        let finish_id = drop_fx.schedule_finish_timer.expect("finish timer armed");
        assert!(mgr.set_finish_timer(finish_id, 99).is_none());

        // Duplicate DropPerformed on an already-finishing source is ignored.
        let dup_fx = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, false);
        assert!(dup_fx.events.is_empty());
        assert!(dup_fx.ended_windows.is_empty());

        let finish_fx = mgr.on_source_event(&1, DragSourceEvent::Finished, false);
        assert_eq!(mgr.finishing_len(), 0);
        assert_eq!(src.cancel_count(), 1);
        assert_eq!(src.destroy_count(), 1);
        assert_eq!(finish_fx.cancel_timers, vec![99]);
        assert!(finish_fx.flush_connection);
        assert!(finish_fx.ended_windows.is_empty());
        assert_eq!(
            finish_fx.events,
            vec![NativeDragEvent {
                source_id: 42,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Finished,
            }]
        );

        // Stale timer expiry after DndFinished is a no-op and never double-destroys.
        let late_fx = mgr.expire_finishing(finish_id);
        assert!(late_fx.events.is_empty());
        assert_eq!(src.destroy_count(), 1);
    }

    #[test]
    fn deferred_ended_for_intra_window_drop_fires_once_on_finished() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let src = FakeSource::new(1);
        mgr.set_active(active_drag(
            src.clone(),
            10,
            5,
            1,
            vec![NativeDragAction::Move],
        ));

        let drop_fx = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, true);
        assert!(drop_fx.ended_windows.is_empty());
        assert!(!mgr.is_active());
        let finish_id = drop_fx.schedule_finish_timer.unwrap();
        assert!(mgr.set_finish_timer(finish_id, 55).is_none());

        let finish_fx = mgr.on_source_event(&1, DragSourceEvent::Finished, false);
        assert_eq!(finish_fx.ended_windows, vec![10]);
        assert_eq!(finish_fx.cancel_timers, vec![55]);
        assert_eq!(src.destroy_count(), 1);
    }

    #[test]
    fn wedged_drop_timeout_cancels_and_never_reports_finished() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let src = FakeSource::new(2);
        mgr.set_active(active_drag(
            src.clone(),
            20,
            99,
            12,
            vec![NativeDragAction::Move],
        ));

        let drop_fx = mgr.on_source_event(&2, DragSourceEvent::DropPerformed, false);
        assert!(!mgr.is_active());
        assert_eq!(drop_fx.ended_windows, vec![20]);
        let finish_id = drop_fx.schedule_finish_timer.unwrap();
        assert!(mgr.set_finish_timer(finish_id, 77).is_none());

        let timeout_fx = mgr.expire_finishing(finish_id);
        assert_eq!(mgr.finishing_len(), 0);
        assert_eq!(src.cancel_count(), 1);
        assert_eq!(src.destroy_count(), 1);
        assert!(timeout_fx.flush_connection);
        assert!(timeout_fx.cancel_timers.is_empty());
        assert!(timeout_fx.ended_windows.is_empty());
        assert_eq!(
            timeout_fx.events,
            vec![NativeDragEvent {
                source_id: 99,
                action: Some(NativeDragAction::Move),
                phase: NativeDragPhase::Cancelled,
            }]
        );
    }

    #[test]
    fn immediate_second_drag_retires_finishing_source_without_duplicate_ended() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let first = FakeSource::new(1);
        mgr.set_active(active_drag(
            first.clone(),
            10,
            1,
            3,
            vec![NativeDragAction::Copy],
        ));

        let drop_fx = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, false);
        let finish_id = drop_fx.schedule_finish_timer.unwrap();
        assert!(mgr.set_finish_timer(finish_id, 101).is_none());

        let retire_fx = mgr.retire_finishing_for_new_drag();
        assert_eq!(mgr.finishing_len(), 0);
        assert_eq!(first.cancel_count(), 1);
        assert_eq!(first.destroy_count(), 1);
        assert_eq!(retire_fx.cancel_timers, vec![101]);
        assert!(retire_fx.flush_connection);
        assert!(retire_fx.ended_windows.is_empty());
        assert_eq!(
            retire_fx.events,
            vec![NativeDragEvent {
                source_id: 1,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Cancelled,
            }]
        );

        let second = FakeSource::new(2);
        mgr.set_active(active_drag(second, 10, 2, 4, vec![NativeDragAction::Copy]));
        assert!(mgr.is_active());
    }

    #[test]
    fn retire_finishing_keeps_actively_sending_source_and_retires_idle_ones() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();

        // Source 1: actively sending with deferred pending_ended.
        let active_transfer = FakeSource::new(1);
        mgr.set_active(active_drag(
            active_transfer.clone(),
            10,
            1,
            3,
            vec![NativeDragAction::Copy],
        ));
        let drop1 = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, true);
        let finish1 = drop1.schedule_finish_timer.unwrap();
        assert!(mgr.set_finish_timer(finish1, 101).is_none());
        active_transfer.set_active_sends(1);

        // Source 2: idle/silent (e.g. VLC never read).
        let idle_source = FakeSource::new(2);
        mgr.set_active(active_drag(
            idle_source.clone(),
            10,
            2,
            4,
            vec![NativeDragAction::Copy],
        ));
        let drop2 = mgr.on_source_event(&2, DragSourceEvent::DropPerformed, false);
        let finish2 = drop2.schedule_finish_timer.unwrap();
        assert!(mgr.set_finish_timer(finish2, 102).is_none());

        // Starting a new drag must retire idle_source immediately while preserving active_transfer.
        let retire_fx = mgr.retire_finishing_for_new_drag();
        assert_eq!(mgr.finishing_len(), 1);
        assert_eq!(idle_source.cancel_count(), 1);
        assert_eq!(idle_source.destroy_count(), 1);
        assert_eq!(retire_fx.cancel_timers, vec![102]);
        assert!(retire_fx.flush_connection);
        assert_eq!(
            retire_fx.events,
            vec![NativeDragEvent {
                source_id: 2,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Cancelled,
            }]
        );
        assert_eq!(active_transfer.cancel_count(), 0);
        assert_eq!(active_transfer.destroy_count(), 0);

        // Even after no active drag remains, finishing source 1 must not emit a stale Ended
        // because pending_ended was cleared when the replacement drag started.
        active_transfer.set_active_sends(0);
        let finish_fx = mgr.on_source_event(&1, DragSourceEvent::Finished, false);
        assert_eq!(mgr.finishing_len(), 0);
        assert_eq!(active_transfer.cancel_count(), 1);
        assert_eq!(active_transfer.destroy_count(), 1);
        assert_eq!(finish_fx.cancel_timers, vec![101]);
        assert!(finish_fx.ended_windows.is_empty());
        assert_eq!(
            finish_fx.events,
            vec![NativeDragEvent {
                source_id: 1,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Finished,
            }]
        );
    }

    #[test]
    fn pointer_enter_and_fresh_button_press_recover_stale_active_drag() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let first = FakeSource::new(1);
        mgr.set_active(active_drag(
            first.clone(),
            10,
            1,
            50,
            vec![NativeDragAction::Copy],
        ));

        // Same serial as drag start does not cancel.
        let same_serial_fx = mgr.on_pointer_button_pressed(50);
        assert!(same_serial_fx.events.is_empty());
        assert!(mgr.is_active());
        assert_eq!(first.destroy_count(), 0);

        // Pointer Enter recovers stale active drag.
        let enter_fx = mgr.on_pointer_enter();
        assert!(!mgr.is_active());
        assert_eq!(first.cancel_count(), 1);
        assert_eq!(first.destroy_count(), 1);
        assert!(enter_fx.flush_connection);
        assert_eq!(enter_fx.retired_icons, vec![1000]);
        assert_eq!(enter_fx.ended_windows, vec![10]);
        assert_eq!(
            enter_fx.events,
            vec![NativeDragEvent {
                source_id: 1,
                action: None,
                phase: NativeDragPhase::Cancelled,
            }]
        );

        // Fresh Button Pressed recovers stale active drag.
        let second = FakeSource::new(2);
        mgr.set_active(active_drag(
            second.clone(),
            10,
            2,
            60,
            vec![NativeDragAction::Copy],
        ));
        let press_fx = mgr.on_pointer_button_pressed(61);
        assert!(!mgr.is_active());
        assert_eq!(second.cancel_count(), 1);
        assert_eq!(second.destroy_count(), 1);
        assert!(press_fx.flush_connection);
        assert_eq!(press_fx.ended_windows, vec![10]);
        assert_eq!(
            press_fx.events,
            vec![NativeDragEvent {
                source_id: 2,
                action: None,
                phase: NativeDragPhase::Cancelled,
            }]
        );
    }

    #[test]
    fn finishing_list_enforces_bounded_cap_by_evicting_oldest() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> = ExternalDragManager::new(2);
        let mut sources = Vec::new();
        for i in 1..=3u32 {
            let src = FakeSource::new(i);
            sources.push(src.clone());
            mgr.set_active(active_drag(
                src,
                10,
                u64::from(i),
                i,
                vec![NativeDragAction::Copy],
            ));
            let fx = mgr.on_source_event(&i, DragSourceEvent::DropPerformed, false);
            let finish_id = fx.schedule_finish_timer.unwrap();
            assert!(mgr.set_finish_timer(finish_id, u64::from(i) * 10).is_none());
            if i == 3 {
                assert_eq!(fx.cancel_timers, vec![10]);
                assert!(fx.flush_connection);
                assert_eq!(
                    fx.events,
                    vec![
                        NativeDragEvent {
                            source_id: 3,
                            action: Some(NativeDragAction::Copy),
                            phase: NativeDragPhase::Dropped,
                        },
                        NativeDragEvent {
                            source_id: 1,
                            action: Some(NativeDragAction::Copy),
                            phase: NativeDragPhase::Cancelled,
                        },
                    ]
                );
            }
        }
        assert_eq!(mgr.finishing_len(), 2);
        assert_eq!(sources[0].destroy_count(), 1);
        assert_eq!(sources[1].destroy_count(), 0);
        assert_eq!(sources[2].destroy_count(), 0);
    }

    #[test]
    fn cancel_drop_window_and_shutdown_clean_up_active_and_finishing_sources() {
        let mut mgr: ExternalDragManager<FakeSource, u32, u32, u64> =
            ExternalDragManager::default();
        let w1_finishing = FakeSource::new(1);
        mgr.set_active(active_drag(
            w1_finishing.clone(),
            1,
            1,
            1,
            vec![NativeDragAction::Copy],
        ));
        let fx = mgr.on_source_event(&1, DragSourceEvent::DropPerformed, false);
        assert!(
            mgr.set_finish_timer(fx.schedule_finish_timer.unwrap(), 11)
                .is_none()
        );

        let w2_finishing = FakeSource::new(2);
        mgr.set_active(active_drag(
            w2_finishing.clone(),
            2,
            2,
            2,
            vec![NativeDragAction::Copy],
        ));
        let fx = mgr.on_source_event(&2, DragSourceEvent::DropPerformed, false);
        assert!(
            mgr.set_finish_timer(fx.schedule_finish_timer.unwrap(), 22)
                .is_none()
        );

        // cancel_for_window(1) removes only window 1's finishing drag without duplicate Ended.
        let (cancelled, fx) = mgr.cancel_for_window(|w| *w == 1);
        assert!(cancelled);
        assert_eq!(w1_finishing.destroy_count(), 1);
        assert_eq!(w2_finishing.destroy_count(), 0);
        assert_eq!(fx.cancel_timers, vec![11]);
        assert!(fx.ended_windows.is_empty());
        assert_eq!(mgr.finishing_len(), 1);

        let (cancelled_again, _) = mgr.cancel_for_window(|w| *w == 1);
        assert!(!cancelled_again);

        // drop_window(2) removes window 2's finishing drag.
        let drop_fx = mgr.drop_window(|w| *w == 2);
        assert_eq!(w2_finishing.destroy_count(), 1);
        assert_eq!(drop_fx.cancel_timers, vec![22]);
        assert!(drop_fx.ended_windows.is_empty());
        assert_eq!(mgr.finishing_len(), 0);

        // shutdown destroys both active and finishing without emitting callbacks.
        let s3 = FakeSource::new(3);
        mgr.set_active(active_drag(
            s3.clone(),
            3,
            3,
            3,
            vec![NativeDragAction::Copy],
        ));
        let fx = mgr.on_source_event(&3, DragSourceEvent::DropPerformed, false);
        assert!(
            mgr.set_finish_timer(fx.schedule_finish_timer.unwrap(), 33)
                .is_none()
        );
        let s4 = FakeSource::new(4);
        mgr.set_active(active_drag(
            s4.clone(),
            4,
            4,
            4,
            vec![NativeDragAction::Copy],
        ));
        let (icons, timers, destroyed) = mgr.shutdown();
        assert!(destroyed);
        assert_eq!(icons, vec![400]);
        assert_eq!(timers, vec![33]);
        assert_eq!(s3.destroy_count(), 1);
        assert_eq!(s4.destroy_count(), 1);
        assert!(!mgr.is_active());
        assert_eq!(mgr.finishing_len(), 0);
    }

    #[test]
    fn timeout_expiry_cancels_in_flight_transfer_write_immediately() {
        use crate::linux::transfer;
        use std::{
            fs::File,
            os::{fd::OwnedFd, unix::net::UnixStream},
            sync::Arc,
            time::Instant,
        };

        struct CancelSource {
            id: u32,
            cancel: transfer::Cancel,
            destroyed: Rc<Cell<usize>>,
        }

        impl DragDataSource for CancelSource {
            type Id = u32;

            fn source_id(&self) -> u32 {
                self.id
            }

            fn has_active_sends(&self) -> bool {
                false
            }

            fn cancel_sends(&self) {
                self.cancel.store(true, Ordering::Release);
            }

            fn destroy_source(&self) {
                self.destroyed.set(self.destroyed.get() + 1);
            }
        }

        let cancel = transfer::cancelled();
        let destroyed = Rc::new(Cell::new(0));
        let mut mgr: ExternalDragManager<CancelSource, u32, u32, u64> =
            ExternalDragManager::default();
        mgr.set_active(ActiveExternalDrag {
            source: CancelSource {
                id: 7,
                cancel: cancel.clone(),
                destroyed: destroyed.clone(),
            },
            token: DragToken::new(),
            icon: None,
            window: 1,
            source_id: 70,
            start_serial: 1,
            action: None,
            offered: vec![NativeDragAction::Copy],
        });

        let drop_fx = mgr.on_source_event(&7, DragSourceEvent::DropPerformed, false);
        let finish_id = drop_fx.schedule_finish_timer.unwrap();

        // Spawn a stalled write larger than the socket buffer whose reader never drains.
        let (_reader, writer) = UnixStream::pair().unwrap();
        let start = Instant::now();
        let writer_thread = std::thread::spawn(move || {
            transfer::write(
                File::from(OwnedFd::from(writer)),
                Arc::from(vec![b'x'; 2 * 1024 * 1024]),
                &cancel,
                Instant::now() + transfer::TRANSFER_TIMEOUT,
            )
        });

        let timeout_fx = mgr.expire_finishing(finish_id);
        assert_eq!(destroyed.get(), 1);
        assert_eq!(
            timeout_fx.events,
            vec![NativeDragEvent {
                source_id: 70,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Cancelled,
            }]
        );

        let write_result = writer_thread.join().unwrap();
        assert_eq!(write_result, Err(gpui::ClipboardReadError::Cancelled));
        assert!(
            start.elapsed() < transfer::TRANSFER_TIMEOUT,
            "stalled write must abort promptly on cancel rather than waiting for TRANSFER_TIMEOUT"
        );
    }
}
