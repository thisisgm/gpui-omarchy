use crate::widgets::{ToastLevel, ToastQueue};

#[test]
fn toast_overflow_protects_errors_and_preserves_fifo() {
    use ToastLevel::{Error, Info, Warning};

    let mut queue = ToastQueue::new(2, 2);
    let error = queue.push(None, "error", Error, 100).unwrap();
    let evicted = queue.push(None, "old visible", Info, 100).unwrap();
    let promoted = queue.push(None, "old waiting", Warning, 100).unwrap();
    let queued_error = queue.push(None, "queued error", Error, 100).unwrap();
    let latest = queue.push(None, "latest", Info, 100).unwrap();
    assert_eq!(
        queue
            .visible()
            .iter()
            .map(|toast| toast.id)
            .collect::<Vec<_>>(),
        [error, promoted]
    );
    assert!(!queue.dismiss(evicted));
    assert!(queue.dismiss(error));
    assert_eq!(queue.visible()[1].id, queued_error);
    assert!(queue.dismiss(promoted));
    assert_eq!(queue.visible()[1].id, latest);

    let mut queue = ToastQueue::new(1, 1);
    queue.push(None, "visible error", Error, 100).unwrap();
    let waiting = queue.push(None, "waiting", Info, 100).unwrap();
    queue.push(None, "waiting error", Error, 100).unwrap();
    assert!(!queue.dismiss(waiting));
    assert_eq!(queue.push(None, "declined", Error, 100), None);
    assert_eq!(queue.visible()[0].message, "visible error");
}

#[test]
fn toast_deduplication_refreshes_visible_and_waiting_entries_in_place() {
    use ToastLevel::{Error, Info, Success};
    let mut queue = ToastQueue::new(1, 1);
    let visible = queue
        .push(Some("job".into()), "starting", Info, 20)
        .unwrap();
    let waiting = queue
        .push(Some("error".into()), "failed", Error, 50)
        .unwrap();

    queue.advance(10);
    assert_eq!(
        queue.push(Some("job".into()), "finished", Success, 30),
        Some(visible)
    );
    assert_eq!(queue.visible()[0].remaining_ms, 30);
    assert_eq!(queue.visible()[0].level, Success);
    assert_eq!(queue.visible()[0].message, "finished");
    assert_eq!(
        queue.push(Some("error".into()), "retrying", Info, 80),
        Some(waiting)
    );

    queue.advance(30);
    assert_eq!(queue.visible()[0].id, waiting);
    assert_eq!(queue.visible()[0].message, "retrying");
    assert_eq!(queue.visible()[0].remaining_ms, 80);
}

#[test]
fn toast_pause_and_expiry_apply_elapsed_time_only_while_visible() {
    let mut queue = ToastQueue::new(1, 2);
    queue.push(None, "first", ToastLevel::Info, 15).unwrap();
    queue.set_paused(true);
    let pending = queue
        .push(Some("pending".into()), "pending", ToastLevel::Info, 25)
        .unwrap();
    queue
        .push(None, "zero duration", ToastLevel::Info, 0)
        .unwrap();
    assert_eq!(
        queue.push(Some("pending".into()), "updated", ToastLevel::Info, 25),
        Some(pending)
    );

    queue.advance(u64::MAX);
    assert!(queue.visible()[0].paused);
    assert_eq!(queue.visible()[0].remaining_ms, 15);
    queue.set_paused(false);

    let mut batched = queue.clone();
    batched.advance(39);
    queue.advance(14);
    queue.advance(25);
    assert_eq!(batched.visible(), queue.visible());
    assert_eq!(queue.visible()[0].id, pending);
    assert_eq!(queue.visible()[0].remaining_ms, 1);
    assert!(!queue.visible()[0].paused);
    queue.advance(1);
    assert!(queue.visible().is_empty());
}

#[test]
fn toast_zero_limits_and_dismissed_waiting_entries_are_safe() {
    let mut disabled = ToastQueue::new(0, 1);
    assert_eq!(disabled.push(None, "disabled", ToastLevel::Info, 100), None);

    let mut visible_only = ToastQueue::new(1, 0);
    let first = visible_only
        .push(None, "first", ToastLevel::Info, 1)
        .unwrap();
    let second = visible_only
        .push(None, "second", ToastLevel::Info, 0)
        .unwrap();
    assert!(!visible_only.dismiss(first));
    assert_eq!(visible_only.visible()[0].id, second);
    visible_only.advance(0);
    assert!(visible_only.visible().is_empty());

    let mut queue = ToastQueue::new(1, 1);
    let first = queue.push(None, "first", ToastLevel::Info, 100).unwrap();
    let waiting = queue.push(None, "waiting", ToastLevel::Info, 100).unwrap();
    assert!(queue.dismiss(waiting));
    assert!(queue.dismiss(first));
    assert!(queue.visible().is_empty());
}
