// Round 8, AND-02..04 / AT-38 / AT-81: UniFFI 0.29.4, cargo test -p terminal-ffi.
use std::thread;
use std::time::{Duration, Instant};
use terminal_ffi::{
    analyze_reviewed_v1, parity_fixture_v1, BarV2, ReviewFacadeV1, ReviewJobV1,
    ReviewSubscriptionV1, ReviewUpdateV1,
};

fn await_update(handle: &ReviewSubscriptionV1, job: ReviewJobV1, limit: u32) -> ReviewUpdateV1 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let batch = handle.next_batch(job, limit);
        assert_eq!(batch.job, Some(job));
        match batch.update {
            ReviewUpdateV1::Pending | ReviewUpdateV1::Running => {
                assert!(
                    Instant::now() < deadline,
                    "review job {job:?} did not finish"
                );
                thread::sleep(Duration::from_millis(1));
            }
            update => return update,
        }
    }
}

#[test]
fn shared_worker_delivers_bounded_batches_with_exact_review_values() {
    let facade = ReviewFacadeV1::new().unwrap();
    let limits = facade.limits();
    assert_eq!(
        (
            limits.max_workers,
            limits.max_queued_jobs,
            limits.max_subscriptions,
            limits.max_series_per_batch
        ),
        (2, 8, 16, 3),
    );
    let handle = facade.subscribe().unwrap();
    drop(facade); // A subscription is valid independently of its facade wrapper.
    let bars: Vec<BarV2> = terminal_application::fixture::daily(1, 260)
        .into_iter()
        .map(BarV2::from)
        .collect();
    let periods = vec![9, 21, 50, 100, 200];
    let expected = analyze_reviewed_v1("h1".into(), bars.clone(), periods.clone()).unwrap();
    let job = handle
        .clone()
        .submit(7, "h1".into(), bars, periods)
        .unwrap();
    let mut actual = Vec::new();
    for more in [true, true, false] {
        let ReviewUpdateV1::Batch {
            mut series,
            has_more,
        } = await_update(&handle, job, 1)
        else {
            panic!("expected a batch for {job:?}");
        };
        assert_eq!(series.len(), 1);
        assert_eq!(has_more, more);
        actual.append(&mut series);
    }
    assert_eq!(actual, expected);
    assert_eq!(
        handle.next_batch(job, u32::MAX).update,
        ReviewUpdateV1::Consumed
    );
    handle.stop();
    handle.stop();
    assert_eq!(
        handle.next_batch(job, u32::MAX).update,
        ReviewUpdateV1::Stopped
    );
}

#[test]
fn parity_fixture_uses_shared_application_review() {
    let expected = analyze_reviewed_v1(
        "d1".into(),
        terminal_application::fixture::daily(1, 260)
            .into_iter()
            .map(BarV2::from)
            .collect(),
        vec![9, 21, 50, 100, 200],
    )
    .unwrap();
    assert_eq!(parity_fixture_v1().unwrap(), expected);
}
