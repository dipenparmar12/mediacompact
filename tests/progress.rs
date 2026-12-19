//! Progress tracking for the batch view: batch totals, item states, removal and attention.

use mediacompact::job::Report;
use mediacompact::progress::{Outcome, State, Tracker, eta, human_duration};
use mediacompact::queue::{Area, QueueEvent};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn report(path: &str, status: &str, reason: Option<&str>, sizes: Option<(u64, u64)>) -> Report {
    let mut r = Report::with(Path::new(path), status, reason.unwrap_or(""));
    r.reason = reason.map(str::to_string);
    if let Some((a, b)) = sizes {
        r.original_bytes = Some(a);
        r.output_bytes = Some(b);
    }
    r
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

#[test]
fn a_batch_counts_items_and_keeps_its_total_fixed() {
    let t = Tracker::new();
    for i in 0..5 {
        t.queued(&p(&format!("D:\\b\\{i}.png")), Area::Batches);
    }
    t.started(&p("D:\\b\\0.png"));
    let s = t.snapshot();
    assert_eq!(
        (s.totals.total, s.totals.waiting, s.totals.running),
        (5, 4, 1)
    );
    t.finished(
        &p("D:\\b\\0.png"),
        &report("D:\\b\\0.png", "compressed", None, Some((1000, 600))),
    );
    let s = t.snapshot();
    assert_eq!(
        s.totals.total, 5,
        "the total stays fixed while items finish"
    );
    assert_eq!((s.totals.finished, s.totals.smaller), (1, 1));
    assert_eq!(s.totals.saved_bytes(), 400);
    assert!((s.totals.fraction() - 0.2).abs() < 1e-9);
}

#[test]
fn queuing_the_same_path_twice_keeps_one_item() {
    let t = Tracker::new();
    t.queued(&p("D:\\a.png"), Area::Folders);
    t.queued(&p("D:\\a.png"), Area::Folders);
    assert_eq!(t.snapshot().totals.total, 1);
}

#[test]
fn removed_items_leave_the_list_and_the_total() {
    let t = Tracker::new();
    t.on_queue(&QueueEvent::Queued(p("D:\\a.png"), Area::Batches));
    t.on_queue(&QueueEvent::Queued(p("D:\\b.png"), Area::Batches));
    t.on_queue(&QueueEvent::Removed(p("D:\\b.png")));
    let s = t.snapshot();
    assert_eq!(s.totals.total, 1);
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].path, p("D:\\a.png"));
}

#[test]
fn requeued_items_go_back_to_waiting() {
    let t = Tracker::new();
    t.queued(&p("D:\\a.png"), Area::Folders);
    t.started(&p("D:\\a.png"));
    t.requeued(&p("D:\\a.png"));
    assert_eq!(t.snapshot().items[0].state, State::Waiting);
}

#[test]
fn a_new_batch_starts_after_the_previous_one_finished_but_rows_stay() {
    let t = Tracker::new();
    t.queued(&p("D:\\a.png"), Area::Folders);
    t.started(&p("D:\\a.png"));
    t.finished(
        &p("D:\\a.png"),
        &report(
            "D:\\a.png",
            "skipped",
            Some("not a PNG, BMP, JPEG or WebP file"),
            None,
        ),
    );
    t.queued(&p("D:\\b.png"), Area::Folders);
    let s = t.snapshot();
    assert_eq!(s.totals.total, 1, "totals cover the new batch only");
    assert_eq!(s.items.len(), 2, "finished rows stay until cleared");
    t.clear_finished(None);
    assert_eq!(t.snapshot().items.len(), 1);
}

#[test]
fn outcomes_are_told_apart_in_plain_terms() {
    let skip = |reason: &str| Outcome::from_report(&report("x", "skipped", Some(reason), None));
    assert!(matches!(
        skip("no candidate was smaller than the original"),
        Outcome::Unchanged(_)
    ));
    assert!(matches!(
        skip("already processed: D:\\x_compressed.png"),
        Outcome::Unchanged(_)
    ));
    assert!(matches!(skip("larger than 64 MB"), Outcome::Skipped(_)));
    assert!(matches!(
        Outcome::from_report(&report("x", "cancelled", Some("stopped by you"), None)),
        Outcome::Cancelled
    ));
    assert!(Outcome::from_report(&report("x", "error", Some("timed out"), None)).is_problem());
}

#[test]
fn repeated_failures_ask_for_attention_until_seen() {
    let t = Tracker::new();
    for i in 0..3 {
        let f = format!("D:\\{i}.png");
        t.queued(&p(&f), Area::Folders);
        t.started(&p(&f));
        t.finished(&p(&f), &report(&f, "error", Some("worker failed"), None));
    }
    assert!(t.snapshot().attention);
    t.acknowledge();
    assert!(!t.snapshot().attention);
}

#[test]
fn results_for_unknown_paths_are_ignored() {
    let t = Tracker::new();
    t.finished(
        &p("D:\\cli.png"),
        &report("D:\\cli.png", "compressed", None, Some((10, 5))),
    );
    assert_eq!(t.snapshot().totals.finished, 0);
}

#[test]
fn time_left_needs_a_few_results() {
    assert_eq!(eta(Duration::from_secs(10), 2, 10), None);
    assert_eq!(eta(Duration::from_secs(10), 5, 10), Some(20));
    assert_eq!(eta(Duration::from_secs(10), 5, 0), None);
    assert_eq!(human_duration(45), "45 s");
    assert_eq!(human_duration(200), "3 min 20 s");
    assert_eq!(human_duration(3900), "1 h 05 min");
}

#[test]
fn a_new_batch_starts_on_a_clean_list_but_recent_results_stay() {
    let t = Tracker::new();
    for name in ["D:\\b\\1.png", "D:\\b\\2.png"] {
        t.queued(&p(name), Area::Batches);
        t.started(&p(name));
    }
    t.finished(
        &p("D:\\b\\1.png"),
        &report("D:\\b\\1.png", "compressed", None, Some((1000, 600))),
    );
    t.finished(
        &p("D:\\b\\2.png"),
        &report("D:\\b\\2.png", "cancelled", Some("stopped by you"), None),
    );
    assert_eq!(t.snapshot().items.len(), 2);

    t.queued(&p("D:\\c\\1.png"), Area::Batches);
    let s = t.snapshot();
    assert_eq!(
        s.items.len(),
        1,
        "the stopped and finished rows of the last run make way"
    );
    assert_eq!(s.items[0].path, p("D:\\c\\1.png"));
    assert_eq!(s.totals.total, 1);
    assert_eq!(t.recent(5).len(), 2, "the tray's Recent menu keeps them");
}

#[test]
fn watched_folder_results_add_to_the_list() {
    let t = Tracker::new();
    t.queued(&p("D:\\w\\1.png"), Area::Folders);
    t.started(&p("D:\\w\\1.png"));
    t.finished(
        &p("D:\\w\\1.png"),
        &report("D:\\w\\1.png", "compressed", None, Some((1000, 600))),
    );
    t.queued(&p("D:\\w\\2.png"), Area::Folders);
    assert_eq!(t.snapshot().items.len(), 2);
}

#[test]
fn a_running_item_removed_by_the_user_leaves_once_stopped() {
    let t = Tracker::new();
    t.queued(&p("D:\\b\\1.png"), Area::Batches);
    t.started(&p("D:\\b\\1.png"));
    t.remove_when_stopped(&p("D:\\b\\1.png"));
    let s = t.snapshot();
    assert!(s.items[0].stop_requested, "shown as stopping until it has");
    t.finished(
        &p("D:\\b\\1.png"),
        &report("D:\\b\\1.png", "cancelled", Some("stopped by you"), None),
    );
    let s = t.snapshot();
    assert!(s.items.is_empty());
    assert!(!s.totals.active());
}
