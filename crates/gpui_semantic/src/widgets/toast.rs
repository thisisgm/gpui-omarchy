use std::collections::VecDeque;

/// Severity used to present and prioritize a toast.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// A visible or queued notification and its remaining display time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub key: Option<String>,
    pub message: String,
    pub level: ToastLevel,
    pub remaining_ms: u64,
    pub paused: bool,
}

/// Bounded FIFO with caller-driven time and protected error toasts.
#[derive(Clone, Debug)]
pub struct ToastQueue {
    max_visible: usize,
    max_queued: usize,
    visible: Vec<Toast>,
    queued: VecDeque<Toast>,
    paused: bool,
    next_id: u64,
}

impl ToastQueue {
    /// Sets independent limits for visible and waiting toasts.
    ///
    /// A zero visible limit disables the queue.
    pub fn new(max_visible: usize, max_queued: usize) -> Self {
        Self {
            max_visible,
            max_queued,
            visible: Vec::new(),
            queued: VecDeque::new(),
            paused: false,
            next_id: 1,
        }
    }

    /// Adds a toast or refreshes a matching key in place, returning its stable ID.
    ///
    /// On overflow, evicts the oldest non-error toast, considering visible and
    /// waiting entries in FIFO order. If only errors remain, declines the new toast.
    pub fn push(
        &mut self,
        key: Option<String>,
        message: impl Into<String>,
        level: ToastLevel,
        remaining_ms: u64,
    ) -> Option<u64> {
        if self.max_visible == 0 {
            return None;
        }
        if let Some(key) = key.as_deref()
            && let Some(existing) = self
                .visible
                .iter_mut()
                .chain(self.queued.iter_mut())
                .find(|toast| toast.key.as_deref() == Some(key))
        {
            existing.message = message.into();
            existing.level = level;
            existing.remaining_ms = remaining_ms;
            return Some(existing.id);
        }

        let next_id = self.next_id.checked_add(1)?;
        if self.visible.len() == self.max_visible && self.queued.len() == self.max_queued {
            if let Some(index) = self
                .visible
                .iter()
                .position(|toast| toast.level != ToastLevel::Error)
            {
                self.visible.remove(index);
                self.fill_visible();
            } else {
                let index = self
                    .queued
                    .iter()
                    .position(|toast| toast.level != ToastLevel::Error)?;
                self.queued.remove(index);
            }
        }

        let id = self.next_id;
        self.next_id = next_id;
        let toast = Toast {
            id,
            key,
            message: message.into(),
            level,
            remaining_ms,
            paused: self.paused,
        };
        if self.visible.len() < self.max_visible {
            self.visible.push(toast);
        } else {
            self.queued.push_back(toast);
        }
        Some(id)
    }

    /// Ages visible, unpaused toasts. Waiting entries start aging on promotion.
    ///
    /// Each promotion occurs at the exact expiration time, so elapsed time
    /// can be delivered in one batch or split across calls.
    pub fn advance(&mut self, mut elapsed_ms: u64) {
        while let Some(expiry) = self
            .visible
            .iter()
            .filter(|toast| !toast.paused)
            .map(|toast| toast.remaining_ms)
            .min()
        {
            let step = elapsed_ms.min(expiry);
            for toast in self.visible.iter_mut().filter(|toast| !toast.paused) {
                toast.remaining_ms -= step;
            }
            if step < expiry {
                break;
            }
            elapsed_ms -= step;
            self.visible
                .retain(|toast| toast.paused || toast.remaining_ms > 0);
            self.fill_visible();
        }
    }

    /// Removes a visible or waiting toast and fills any visible slot it freed.
    pub fn dismiss(&mut self, id: u64) -> bool {
        if let Some(index) = self.visible.iter().position(|toast| toast.id == id) {
            self.visible.remove(index);
            self.fill_visible();
            true
        } else if let Some(index) = self.queued.iter().position(|toast| toast.id == id) {
            self.queued.remove(index);
            true
        } else {
            false
        }
    }

    /// Pauses or resumes display time for existing and newly added toasts.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        for toast in self.visible.iter_mut().chain(self.queued.iter_mut()) {
            toast.paused = paused;
        }
    }

    pub fn visible(&self) -> &[Toast] {
        &self.visible
    }

    fn fill_visible(&mut self) {
        while self.visible.len() < self.max_visible {
            let Some(toast) = self.queued.pop_front() else {
                break;
            };
            self.visible.push(toast);
        }
    }
}
