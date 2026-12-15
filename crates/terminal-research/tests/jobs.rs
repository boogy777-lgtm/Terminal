mod support;

use support::{
    ema_rejected_fixture, ema_rejected_plan, ema_short_dataset, ema_short_rows, late_label_plan,
    macro_fixture, observe, plan, MacroCase, FOLDS,
};
use terminal_research::evaluation::{walk_forward, Status};
use terminal_research::hypotheses::Definition;
use terminal_research::jobs::{JobId, JobStatus, Limits, Phase, Quota, ResearchJobs, SubmitError};
use terminal_research::{Dataset, Error};

const LIMITS: Limits = Limits {
    max_pending_jobs: 3,
    max_resident_jobs: 4,
    max_examples_per_job: 512,
    max_folds_per_job: 2,
    max_identifier_bytes_per_job: 1024,
    max_pending_work: 4096,
};

fn aligned() -> Dataset {
    macro_fixture(MacroCase::Aligned)
}

fn assert_quota(result: Result<JobId, SubmitError>, expected: Quota) {
    assert!(
        matches!(result, Err(SubmitError::Quota(actual)) if actual == expected),
        "expected {expected:?}, got {result:?}"
    );
}

fn assert_progress(jobs: &ResearchJobs, id: JobId, phase: Phase, completed_folds: usize) {
    assert_eq!(
        jobs.status(id),
        Some(JobStatus {
            phase,
            completed_folds,
            total_folds: FOLDS.len(),
        })
    );
}

#[test]
fn owner_runs_one_fold_per_turn_and_observers_reconnect_by_id() {
    let data = aligned();
    let expected = walk_forward(&data, plan(&FOLDS)).unwrap();
    assert_eq!(expected.status, Status::Supported);
    let mut jobs = ResearchJobs::new(LIMITS);
    let id = {
        let folds = FOLDS;
        jobs.submit(data, plan(&folds)).unwrap()
    };

    assert_progress(&jobs, id, Phase::Queued, 0);
    assert!(jobs.report(id).is_none());
    assert_eq!(jobs.advance(), Some(id));

    // The owner retains progress across a paused runtime and disconnected UI.
    for _ in 0..3 {
        assert_progress(&jobs, id, Phase::Running, 1);
        assert!(jobs.report(id).is_none());
    }

    assert_eq!(jobs.advance(), Some(id));
    assert_progress(&jobs, id, Phase::Completed, 2);
    assert_eq!(jobs.report(id), Some(&expected));
    assert_eq!(jobs.advance(), None);
    assert!(!jobs.cancel(id));
    assert_eq!(jobs.report(id), Some(&expected));
    assert!(jobs.forget(id));
    assert!(jobs.status(id).is_none());
    assert!(jobs.report(id).is_none());
}

#[test]
fn stepped_reports_match_synchronous_negative_and_insufficient_controls() {
    let cases = [
        (macro_fixture(MacroCase::Reverse), plan(&FOLDS)),
        (macro_fixture(MacroCase::LateLabel), late_label_plan()),
        (ema_rejected_fixture().unwrap(), ema_rejected_plan()),
        (
            ema_short_dataset(&observe(&ema_short_rows())).unwrap(),
            plan(&FOLDS),
        ),
    ];
    let mut jobs = ResearchJobs::new(LIMITS);
    for (data, setup) in cases {
        let expected = walk_forward(&data, setup).unwrap();
        let id = jobs.submit(data, setup).unwrap();
        for _ in setup.folds {
            assert_eq!(jobs.advance(), Some(id));
        }
        assert_eq!(jobs.report(id), Some(&expected));
        assert!(jobs.forget(id));
    }
}

#[test]
fn cancellation_releases_only_outstanding_work_and_never_publishes() {
    let data = aligned();
    let fold_work = data.examples.len() + 1;
    let mut jobs = ResearchJobs::new(Limits {
        max_pending_work: 3 * fold_work,
        ..LIMITS
    });
    let first = jobs.submit(data, plan(&FOLDS)).unwrap();
    assert_quota(jobs.submit(aligned(), plan(&FOLDS)), Quota::Work);

    assert_eq!(jobs.advance(), Some(first));
    let second = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert!(jobs.cancel(first));
    assert_progress(&jobs, first, Phase::Cancelled, 1);
    assert!(jobs.report(first).is_none());
    assert!(!jobs.cancel(first));
    assert_quota(jobs.submit(aligned(), plan(&FOLDS)), Quota::Work);

    assert!(jobs.cancel(second));
    assert_progress(&jobs, second, Phase::Cancelled, 0);
    assert_eq!(jobs.advance(), None);
    assert!(jobs.report(second).is_none());
    let third = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert!(third.get() > second.get() && second.get() > first.get());
    assert_eq!(jobs.advance(), Some(third));
    let fourth = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert_eq!(jobs.advance(), Some(third));
    assert!(jobs.report(third).is_some());
    assert_progress(&jobs, fourth, Phase::Queued, 0);
    assert_eq!(jobs.advance(), Some(fourth));
    assert_eq!(jobs.advance(), Some(fourth));
    assert!(jobs.report(fourth).is_some());
}

#[test]
fn pending_and_resident_limits_apply_independently() {
    let mut jobs = ResearchJobs::new(Limits {
        max_pending_jobs: 1,
        max_resident_jobs: 2,
        ..LIMITS
    });
    let first = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert_quota(jobs.submit(aligned(), plan(&FOLDS)), Quota::PendingJobs);
    assert_eq!(jobs.advance(), Some(first));
    assert_quota(jobs.submit(aligned(), plan(&FOLDS)), Quota::PendingJobs);
    assert_eq!(jobs.advance(), Some(first));

    let second = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert!(!jobs.forget(second));
    assert!(jobs.cancel(second));
    assert_quota(jobs.submit(aligned(), plan(&FOLDS)), Quota::ResidentJobs);

    assert!(jobs.forget(first));
    assert!(!jobs.cancel(first));
    let third = jobs.submit(aligned(), plan(&FOLDS)).unwrap();
    assert!(third.get() > second.get());
    assert_progress(&jobs, second, Phase::Cancelled, 0);
    assert!(jobs.forget(second));
    assert!(jobs.status(second).is_none());
}

#[test]
fn input_quotas_bound_examples_folds_nested_identifiers_and_work() {
    let count = aligned().examples.len();
    for (limits, quota) in [
        (
            Limits {
                max_examples_per_job: count - 1,
                ..LIMITS
            },
            Quota::Examples,
        ),
        (
            Limits {
                max_folds_per_job: FOLDS.len() - 1,
                ..LIMITS
            },
            Quota::Folds,
        ),
        (
            Limits {
                max_pending_work: (count + 1) * FOLDS.len() - 1,
                ..LIMITS
            },
            Quota::Work,
        ),
    ] {
        let mut jobs = ResearchJobs::new(limits);
        assert_quota(jobs.submit(aligned(), plan(&FOLDS)), quota);
        assert_eq!(jobs.advance(), None);
    }

    let mut data = aligned();
    let Definition::MacroLeadLag(rule) = &mut data.scope.definition else {
        panic!("expected macro fixture");
    };
    rule.factor
        .lineage
        .reserve(LIMITS.max_identifier_bytes_per_job);
    let mut jobs = ResearchJobs::new(LIMITS);
    assert_quota(jobs.submit(data, plan(&FOLDS)), Quota::IdentifierBytes);
    assert_eq!(jobs.advance(), None);

    let mut positioning = aligned();
    positioning.scope.definition =
        Definition::Positioning(terminal_research::hypotheses::PositioningRule {
            family: terminal_domain::positioning::Family::new(
                &"F".repeat(LIMITS.max_identifier_bytes_per_job),
            )
            .unwrap(),
            cohort: terminal_domain::positioning::Cohort::LegalEntity,
            lookback_seconds: 300,
            max_age_seconds: 360,
            target_span: 300,
            target_change: terminal_analytics::macro_context::Change::Absolute,
            threshold: 0.0,
            inverse: false,
        });
    assert_quota(
        jobs.submit(positioning, plan(&FOLDS)),
        Quota::IdentifierBytes,
    );
    assert_eq!(jobs.advance(), None);
}

#[test]
fn invalid_plans_do_not_consume_admission_capacity() {
    let data = aligned();
    let mut jobs = ResearchJobs::new(Limits {
        max_pending_jobs: 1,
        max_resident_jobs: 1,
        max_examples_per_job: data.examples.len(),
        max_pending_work: (data.examples.len() + 1) * FOLDS.len(),
        ..LIMITS
    });
    let overlapping = [FOLDS[0], FOLDS[0]];
    assert!(matches!(
        jobs.submit(data, plan(&overlapping)),
        Err(SubmitError::Invalid(Error::Invalid(_)))
    ));
    assert_eq!(jobs.advance(), None);

    let mut data = aligned();
    data.examples.reserve(LIMITS.max_examples_per_job);
    assert!(jobs.submit(data, plan(&FOLDS)).is_ok());
}
