use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{App, Subscription};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    entries: BTreeMap<String, Value>,
}

type Save = Box<dyn Fn(&App) -> serde_json::Result<Value>>;
type Restore = Box<dyn Fn(&mut App, Value)>;

struct Hook {
    save: Save,
    restore: Restore,
}

#[derive(Default)]
pub(crate) struct DevState(Rc<RefCell<BTreeMap<String, Rc<Hook>>>>);

impl App {
    /// Registers named development state that can survive a hot reload. Keep
    /// the subscription alive for as long as the state is mounted.
    ///
    /// A new registration for the same name replaces the previous one. Values
    /// that cannot be decoded into the new type are skipped on restore.
    pub fn register_dev_state<T: Serialize + DeserializeOwned + 'static>(
        &mut self,
        name: impl Into<String>,
        save: impl Fn(&App) -> T + 'static,
        restore: impl Fn(&mut App, T) + 'static,
    ) -> Subscription {
        let name = name.into();
        let hook = Rc::new(Hook {
            save: Box::new(move |cx| serde_json::to_value(save(cx))),
            restore: Box::new(move |cx, value| {
                if let Ok(value) = serde_json::from_value(value) {
                    restore(cx, value);
                }
            }),
        });
        let registry = &self.dev_state.0;
        let replaced = registry.borrow_mut().insert(name.clone(), hook.clone());
        drop(replaced);
        let registry = Rc::downgrade(registry);
        let hook = Rc::downgrade(&hook);
        Subscription::new(move || {
            if let Some(registry) = registry.upgrade() {
                let mut entries = registry.borrow_mut();
                let owns_entry = entries
                    .get(&name)
                    .is_some_and(|entry| Rc::as_ptr(entry) == hook.as_ptr());
                if owns_entry {
                    let removed = entries.remove(&name);
                    drop(entries);
                    drop(removed);
                }
            }
        })
    }

    /// Serializes registered state by name in a versioned JSON envelope.
    /// A hook whose value fails serialization is omitted.
    pub fn save_dev_state(&self) -> serde_json::Result<Vec<u8>> {
        let hooks = self.dev_state.0.borrow().clone();
        let entries = hooks
            .iter()
            .filter_map(|(name, hook)| (hook.save)(self).ok().map(|value| (name.clone(), value)))
            .collect();
        serde_json::to_vec(&Envelope {
            version: VERSION,
            entries,
        })
    }

    /// Restores entries supported by the current registrations. Malformed or
    /// unsupported envelopes and unrecognized entries are ignored.
    pub fn restore_dev_state(&mut self, bytes: &[u8]) {
        let Ok(envelope) = serde_json::from_slice::<Envelope>(bytes) else {
            return;
        };
        if envelope.version != VERSION {
            return;
        }
        for (name, value) in envelope.entries {
            let hook = self.dev_state.0.borrow().get(&name).cloned();
            if let Some(hook) = hook {
                (hook.restore)(self, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use crate::{AppContext, TestAppContext};

    #[gpui::test]
    fn dev_state_round_trip_and_cleanup(cx: &mut TestAppContext) {
        let entry = cx.new(|_| Cell::new(42_u32));
        let weak = entry.downgrade();
        cx.update(|cx| {
            let save = entry.clone();
            let restore = entry.clone();
            let hook = cx.register_dev_state(
                "z",
                move |cx| save.read(cx).get(),
                move |cx, value| restore.read(cx).set(value),
            );
            let other = Rc::new(Cell::new(7_u32));
            let read = other.clone();
            let write = other.clone();
            let second =
                cx.register_dev_state("a", move |_| read.get(), move |_, value| write.set(value));
            let data = cx.save_dev_state().unwrap();
            assert_eq!(data, br#"{"version":1,"entries":{"a":7,"z":42}}"#);
            entry.read(cx).set(11);
            cx.restore_dev_state(&data);
            assert_eq!(entry.read(cx).get(), 42);

            cx.restore_dev_state(br#"{"version":1,"entries":{"a":17,"z":"corrupt","unknown":5}}"#);
            cx.restore_dev_state(br#"{"version":99,"entries":{"z":12}}"#);
            cx.restore_dev_state(b"invalid JSON");
            assert_eq!(entry.read(cx).get(), 42);
            assert_eq!(other.get(), 17);
            drop(hook);
            drop(second);
            let after_unmount = cx.save_dev_state().unwrap();
            assert_eq!(after_unmount, br#"{"version":1,"entries":{}}"#);
        });
        drop(entry);
        cx.update(|_| assert!(weak.upgrade().is_none()));
    }
}
