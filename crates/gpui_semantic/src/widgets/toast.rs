use std::{
    cmp::Reverse,
    collections::{BinaryHeap, VecDeque},
};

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
    #[cfg(test)]
    advance_work: usize,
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
            #[cfg(test)]
            advance_work: 0,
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
    pub fn advance(&mut self, elapsed_ms: u64) {
        #[cfg(test)]
        {
            self.advance_work = 0;
        }
        if self.paused {
            return;
        }

        let has_waiting = !self.queued.is_empty();
        let mut expiries = Vec::new();
        self.visible.retain_mut(|toast| {
            #[cfg(test)]
            {
                self.advance_work += 1;
            }
            if toast.remaining_ms > elapsed_ms {
                toast.remaining_ms -= elapsed_ms;
                return true;
            }
            if has_waiting {
                expiries.push(Reverse(toast.remaining_ms));
            }
            false
        });

        // Only slots that open during this call need an event in the heap.
        let mut expiries = BinaryHeap::from(expiries);
        while let Some(&Reverse(expiry)) = expiries.peek() {
            let Some(mut toast) = self.queued.pop_front() else {
                break;
            };
            expiries.pop();
            #[cfg(test)]
            {
                self.advance_work += 1;
            }
            let elapsed_since_promotion = elapsed_ms - expiry;
            if toast.remaining_ms <= elapsed_since_promotion {
                expiries.push(Reverse(expiry + toast.remaining_ms));
            } else {
                toast.remaining_ms -= elapsed_since_promotion;
                self.visible.push(toast);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn advance_work(&self) -> usize {
        self.advance_work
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
