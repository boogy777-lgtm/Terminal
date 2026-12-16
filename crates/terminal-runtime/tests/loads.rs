#[path = "../src/journal_fixture.rs"]
mod journal_fixture;
#[path = "../../../TESTS/support/pressure_journal.rs"]
pub mod pressure_journal;
#[path = "../../terminal-research/tests/support/mod.rs"]
pub mod research_fixture;

use terminal_application::snapshot::AnalysisQueries;
use terminal_runtime::loads::*;
use terminal_runtime::{ClosedBar, Profile, Runtime};

fn resources(network: u64, cpu: u64, disk: u64, memory: u64) -> Resources {
    Resources {
        network,
        cpu,
        disk,
        memory,
    }
}

fn scheduler() -> Scheduler {
    Scheduler::new(Limits {
        resources: resources(2, 2, 1, 100),
        queued: 16,
        records: 32,
        subscribers: 32,
    })
}

fn request(key: &str, priority: Priority, resources: Resources) -> Request {
    Request {
        resource: Resource {
            kind: ResourceKind("test".into()),
            key: ResourceKey(key.into()),
            version: 1,
        },
        resources,
        dependencies: vec![],
        priority,
        deadline: None,
    }
}

#[test]
fn shared_subscribers_are_independent_and_priority_is_dynamic() {
    let mut s = scheduler();
    let low = s
        .request(request("shared", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let high = s
        .request(request("shared", Priority::Control, resources(0, 1, 0, 0)))
        .unwrap();
    assert_eq!(low.resource, high.resource);
    let other = s
        .request(request("other", Priority::Active, resources(0, 1, 0, 0)))
        .unwrap();
    s.cancel(high).unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, other.resource);
    s.set_priority(low, Priority::Recovery).unwrap();
    let job = s.dispatch().unwrap();
    assert_eq!(job.token.resource, low.resource);
    assert_eq!(s.complete(job.token, Ok(())), Ok(Completion::Publish));
    assert_eq!(s.status(low).unwrap().state, State::Ready);
    assert_eq!(
        s.status(high).unwrap().subscription,
        Subscription::Cancelled
    );
    assert_eq!(
        s.request(request("shared", Priority::Active, resources(0, 2, 0, 0))),
        Err(Error::Incompatible)
    );
}

#[test]
fn cancelled_blocking_work_keeps_resources_and_old_completion_is_discarded() {
    let mut s = scheduler();
    let old = s
        .request(request("model", Priority::Research, resources(0, 2, 0, 80)))
        .unwrap();
    let work = s.dispatch().unwrap();
    s.cancel(old).unwrap();
    s.release(old).unwrap();
    assert_eq!(s.is_cancelled(work.token), Ok(true));
    assert_eq!(s.collect(10), 0);
    assert_eq!(s.used(), resources(0, 2, 0, 80));
    let replacement = s
        .request(request("model", Priority::Control, resources(0, 1, 0, 20)))
        .unwrap();
    assert_ne!(replacement.resource, old.resource);
    assert!(s.dispatch().is_none());
    assert_eq!(s.complete(work.token, Ok(())), Ok(Completion::Discard));
    assert_eq!(s.complete(work.token, Ok(())), Err(Error::StaleCompletion));
    assert_eq!(s.collect(10), 1);
    assert_eq!(s.dispatch().unwrap().token.resource, replacement.resource);
}

#[test]
fn previous_attempt_cannot_complete_a_retry_or_release_its_capacity() {
    let mut s = scheduler();
    let h = s
        .request(request("x", Priority::Control, resources(0, 2, 0, 10)))
        .unwrap();
    let first = s.dispatch().unwrap();
    s.complete(first.token, Err(1)).unwrap();
    s.retry(h).unwrap();
    let second = s.dispatch().unwrap();
    assert_ne!(first.token, second.token);
    assert_eq!(s.complete(first.token, Ok(())), Err(Error::StaleCompletion));
    assert_eq!(s.used(), resources(0, 2, 0, 10));
    assert_eq!(s.complete(second.token, Ok(())), Ok(Completion::Publish));
}

#[test]
fn newer_generation_can_finish_before_retired_worker() {
    let mut s = scheduler();
    let old = s
        .request(request("x", Priority::Active, resources(0, 1, 0, 10)))
        .unwrap();
    let old_work = s.dispatch().unwrap();
    s.release(old).unwrap();
    let new = s
        .request(request("x", Priority::Active, resources(0, 1, 0, 10)))
        .unwrap();
    let new_work = s.dispatch().unwrap();
    assert_eq!(s.complete(new_work.token, Ok(())), Ok(Completion::Publish));
    assert_eq!(s.complete(old_work.token, Ok(())), Ok(Completion::Discard));
    assert_eq!(s.status(new).unwrap().state, State::Ready);
}

#[test]
fn dependencies_inherit_priority_and_failure_is_local_and_retry_explicit() {
    let mut s = scheduler();
    let base = s
        .request(request("base", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let mut child_req = request("child", Priority::Control, resources(0, 1, 0, 0));
    child_req.dependencies.push(base.resource);
    let child = s.request(child_req).unwrap();
    let independent = s
        .request(request(
            "independent",
            Priority::Active,
            resources(0, 1, 0, 0),
        ))
        .unwrap();
    let work = s.dispatch().unwrap();
    assert_eq!(work.token.resource, base.resource);
    s.complete(work.token, Err(7)).unwrap();
    assert_eq!(
        s.status(child).unwrap().state,
        State::Failed(Failure::Dependency(base.resource))
    );
    assert_eq!(s.dispatch().unwrap().token.resource, independent.resource);
    s.retry(base).unwrap();
    s.retry(child).unwrap();
    let work = s.dispatch().unwrap();
    assert_eq!(work.token.resource, base.resource);
    s.complete(work.token, Ok(())).unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, child.resource);
}

#[test]
fn dependencies_retain_prerequisites_after_their_consumer_leaves() {
    let mut s = scheduler();
    let base = s
        .request(request("base", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let mut r = request("child", Priority::Control, resources(0, 1, 0, 0));
    r.dependencies.push(base.resource);
    let child = s.request(r).unwrap();
    s.release(base).unwrap();
    assert_eq!(s.collect(10), 0);
    let base_work = s.dispatch().unwrap();
    assert_eq!(base_work.token.resource, base.resource);
    s.complete(base_work.token, Ok(())).unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, child.resource);
}

#[test]
fn deadlines_are_per_subscriber_and_time_is_monotonic() {
    let mut s = scheduler();
    let mut r = request("x", Priority::Control, resources(0, 1, 0, 0));
    r.deadline = Some(5);
    let a = s.request(r).unwrap();
    let b = s
        .request(request("x", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    s.advance(5).unwrap();
    assert_eq!(s.status(a).unwrap().subscription, Subscription::Expired);
    assert_eq!(s.status(b).unwrap().subscription, Subscription::Active);
    assert_eq!(s.advance(4), Err(Error::TimeWentBackwards));
    let work = s.dispatch().unwrap();
    s.cancel(b).unwrap();
    assert_eq!(s.complete(work.token, Ok(())), Ok(Completion::Discard));
}

#[test]
fn contention_selects_fitting_work_and_enforces_every_dimension() {
    let mut s = scheduler();
    let slow = s
        .request(request("slow", Priority::Research, resources(1, 0, 1, 60)))
        .unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, slow.resource);
    let blocked = s
        .request(request("blocked", Priority::Control, resources(0, 0, 1, 0)))
        .unwrap();
    let local = s
        .request(request("local", Priority::Active, resources(0, 1, 0, 40)))
        .unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, local.resource);
    assert!(s.dispatch().is_none());
    assert_eq!(s.used(), resources(1, 1, 1, 100));
    assert_eq!(s.status(blocked).unwrap().state, State::Queued);
    assert_eq!(
        s.request(request("too-big", Priority::Control, resources(3, 0, 0, 0))),
        Err(Error::TooLarge)
    );
}

#[test]
fn bounded_capacity_and_collection_never_hide_live_handles() {
    let mut s = Scheduler::new(Limits {
        resources: resources(1, 1, 1, 1),
        queued: 1,
        records: 2,
        subscribers: 2,
    });
    let a = s
        .request(request("a", Priority::Active, resources(0, 0, 0, 0)))
        .unwrap();
    assert_eq!(
        s.request(request("b", Priority::Active, resources(0, 0, 0, 0))),
        Err(Error::Capacity)
    );
    let aa = s
        .request(request("a", Priority::Active, resources(0, 0, 0, 0)))
        .unwrap();
    assert_eq!(
        s.request(request("a", Priority::Active, resources(0, 0, 0, 0))),
        Err(Error::Capacity)
    );
    s.cancel(a).unwrap();
    s.cancel(aa).unwrap();
    assert_eq!(s.collect(100), 0);
    s.release(a).unwrap();
    s.release(aa).unwrap();
    assert_eq!(s.collect(0), 0);
    assert_eq!(s.collect(1), 1);
    assert_eq!(s.status(a), Err(Error::UnknownHandle));
}

#[test]
fn metadata_is_rejected_before_dependency_validation() {
    let mut s = scheduler();
    let mut long_key = request("x", Priority::Active, Resources::default());
    long_key.resource.key.0 = "é".repeat(MAX_IDENTIFIER_BYTES / 2 + 1);
    assert_eq!(s.request(long_key), Err(Error::IdentifierTooLong));
    let mut long_kind = request("x", Priority::Active, Resources::default());
    long_kind.resource.kind.0 = "x".repeat(MAX_IDENTIFIER_BYTES + 1);
    assert_eq!(s.request(long_kind), Err(Error::IdentifierTooLong));
    let mut too_many = request("x", Priority::Active, Resources::default());
    too_many.dependencies = vec![ResourceId(0); MAX_DEPENDENCIES + 1];
    assert_eq!(s.request(too_many), Err(Error::TooManyDependencies));
    assert_eq!(s.record_count(), 0);
    assert_eq!(s.subscriber_count(), 0);
}

#[test]
fn failed_transitive_dependencies_keep_ready_siblings_for_retry_until_last_root_leaves() {
    let mut s = scheduler();
    let ready = s
        .request(request("ready", Priority::Active, Resources::default()))
        .unwrap();
    let failed = s
        .request(request("failed", Priority::Active, Resources::default()))
        .unwrap();
    let mut parent_request = request("parent", Priority::Active, Resources::default());
    parent_request.dependencies = vec![ready.resource, failed.resource];
    parent_request.deadline = Some(5);
    let parent = s.request(parent_request.clone()).unwrap();
    let mut child_request = request("child", Priority::Active, Resources::default());
    child_request.dependencies.push(parent.resource);
    let child = s.request(child_request).unwrap();
    let ready_work = s.dispatch().unwrap();
    assert_eq!(ready_work.token.resource, ready.resource);
    s.complete(ready_work.token, Ok(())).unwrap();
    s.release(ready).unwrap();
    let failed_work = s.dispatch().unwrap();
    assert_eq!(failed_work.token.resource, failed.resource);
    s.complete(failed_work.token, Err(1)).unwrap();
    assert_eq!(
        s.status(parent).unwrap().state,
        State::Failed(Failure::Dependency(failed.resource))
    );
    assert_eq!(
        s.status(child).unwrap().state,
        State::Failed(Failure::Dependency(parent.resource))
    );
    s.advance(5).unwrap();
    s.release(parent).unwrap();
    assert_eq!(s.collect(10), 0);

    parent_request.deadline = None;
    let parent_again = s.request(parent_request).unwrap();
    assert_eq!(parent_again.resource, parent.resource);
    s.retry(failed).unwrap();
    let failed_retry = s.dispatch().unwrap();
    assert_eq!(failed_retry.token.resource, failed.resource);
    s.complete(failed_retry.token, Ok(())).unwrap();
    s.retry(parent_again).unwrap();
    let parent_retry = s.dispatch().unwrap();
    assert_eq!(parent_retry.token.resource, parent.resource);
    s.complete(parent_retry.token, Ok(())).unwrap();
    s.release(failed).unwrap();
    s.release(parent_again).unwrap();
    s.retry(child).unwrap();
    let child_retry = s.dispatch().unwrap();
    assert_eq!(child_retry.token.resource, child.resource);
    s.complete(child_retry.token, Ok(())).unwrap();
    s.release(child).unwrap();
    assert_eq!(s.collect(10), 4);
    assert_eq!(s.record_count(), 0);
}

#[test]
fn expired_last_root_unpins_failed_graph_without_releasing_running_work() {
    let mut s = scheduler();
    let dep = s
        .request(request("dep", Priority::Active, resources(0, 1, 0, 0)))
        .unwrap();
    let mut parent_request = request("parent", Priority::Active, Resources::default());
    parent_request.dependencies.push(dep.resource);
    parent_request.deadline = Some(5);
    let parent = s.request(parent_request).unwrap();
    let work = s.dispatch().unwrap();
    s.complete(work.token, Err(1)).unwrap();
    s.release(dep).unwrap();
    assert_eq!(s.collect(10), 0);
    s.advance(5).unwrap();
    assert_eq!(s.status(parent).unwrap().state, State::Cancelled);
    assert_eq!(s.collect(10), 1);
    s.release(parent).unwrap();
    assert_eq!(s.collect(10), 1);

    let mut running_request = request("running", Priority::Active, resources(0, 1, 0, 0));
    running_request.deadline = Some(6);
    let running = s.request(running_request).unwrap();
    let work = s.dispatch().unwrap();
    s.advance(6).unwrap();
    s.release(running).unwrap();
    assert_eq!(s.collect(10), 0);
    assert_eq!(s.used(), resources(0, 1, 0, 0));
    assert_eq!(s.complete(work.token, Ok(())), Ok(Completion::Discard));
    assert_eq!(s.collect(10), 1);
}

#[test]
fn urgent_work_defers_research_but_not_other_fitting_work() {
    let mut s = scheduler();
    let old = s
        .request(request("old", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let old_work = s.dispatch().unwrap();
    let urgent = s
        .request(request("urgent", Priority::Recovery, resources(0, 2, 0, 0)))
        .unwrap();
    let next = s
        .request(request("next", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let active = s
        .request(request("active", Priority::Active, resources(1, 0, 0, 0)))
        .unwrap();
    let active_work = s.dispatch().unwrap();
    assert_eq!(active_work.token.resource, active.resource);
    assert!(s.dispatch().is_none());
    assert_eq!(s.status(next).unwrap().state, State::Queued);
    assert_eq!(s.used(), resources(1, 1, 0, 0));
    s.complete(old_work.token, Ok(())).unwrap();
    let recovery = s.dispatch().unwrap();
    assert_eq!(recovery.token.resource, urgent.resource);
    s.complete(active_work.token, Ok(())).unwrap();
    s.complete(recovery.token, Ok(())).unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, next.resource);
    assert_eq!(s.status(old).unwrap().state, State::Ready);
}

#[test]
fn inherited_urgent_prerequisite_runs_while_unrelated_research_waits() {
    let mut s = scheduler();
    let base = s
        .request(request("base", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let unrelated = s
        .request(request(
            "unrelated",
            Priority::Research,
            resources(0, 1, 0, 0),
        ))
        .unwrap();
    let mut r = request("control", Priority::Control, resources(0, 1, 0, 0));
    r.dependencies.push(base.resource);
    let control = s.request(r).unwrap();
    let work = s.dispatch().unwrap();
    assert_eq!(work.token.resource, base.resource);
    assert!(
        s.dispatch().is_none(),
        "loading inherited priority is urgent"
    );
    s.complete(work.token, Ok(())).unwrap();
    let work = s.dispatch().unwrap();
    assert_eq!(work.token.resource, control.resource);
    assert!(
        s.dispatch().is_none(),
        "loading control also defers research"
    );
    s.complete(work.token, Ok(())).unwrap();
    assert_eq!(s.dispatch().unwrap().token.resource, unrelated.resource);
}

#[test]
fn terminal_or_unsubscribed_urgent_work_does_not_stall_research() {
    for ending in ["ready", "failed", "cancelled", "expired"] {
        let mut s = scheduler();
        let mut r = request("urgent", Priority::Control, resources(0, 1, 0, 0));
        if ending == "expired" {
            r.deadline = Some(1);
        }
        let urgent = s.request(r).unwrap();
        let work = s.dispatch().unwrap();
        match ending {
            "ready" => {
                s.complete(work.token, Ok(())).unwrap();
            }
            "failed" => {
                s.complete(work.token, Err(9)).unwrap();
            }
            "cancelled" => {
                s.cancel(urgent).unwrap();
            }
            "expired" => {
                s.advance(1).unwrap();
            }
            _ => unreachable!(),
        }
        let research = s
            .request(request(
                "research",
                Priority::Research,
                resources(0, 1, 0, 0),
            ))
            .unwrap();
        assert_eq!(
            s.dispatch().unwrap().token.resource,
            research.resource,
            "{ending}"
        );
        if matches!(ending, "cancelled" | "expired") {
            assert_eq!(s.used().cpu, 2, "retired flight keeps its lease");
            assert_eq!(s.complete(work.token, Ok(())), Ok(Completion::Discard));
        }
    }
}

#[test]
fn withdrawing_queued_urgent_subscriber_immediately_resumes_research() {
    for expire in [false, true] {
        let mut s = scheduler();
        s.request(request("old", Priority::Research, resources(0, 1, 0, 0)))
            .unwrap();
        let old = s.dispatch().unwrap();
        let mut r = request("urgent", Priority::Recovery, resources(0, 2, 0, 0));
        if expire {
            r.deadline = Some(1);
        }
        let urgent = s.request(r).unwrap();
        let research = s
            .request(request("next", Priority::Research, resources(0, 1, 0, 0)))
            .unwrap();
        assert!(s.dispatch().is_none());
        if expire {
            s.advance(1).unwrap();
        } else {
            s.cancel(urgent).unwrap();
        }
        let next = s.dispatch().unwrap();
        assert_eq!(next.token.resource, research.resource);
        s.complete(old.token, Ok(())).unwrap();
        s.complete(next.token, Ok(())).unwrap();
    }
}

#[test]
fn real_recovery_runs_between_research_folds_without_changing_results() {
    use pressure_journal::{Fault, Operation, PressureJournal};
    use research_fixture::{macro_fixture, plan, MacroCase, FOLDS};
    use terminal_research::evaluation::walk_forward;
    use terminal_research::jobs::{Limits as ResearchLimits, Phase, ResearchJobs};

    let data = macro_fixture(MacroCase::Aligned);
    let expected_report = walk_forward(&data, plan(&FOLDS)).unwrap();
    let mut jobs = ResearchJobs::new(ResearchLimits {
        max_pending_jobs: 3,
        max_resident_jobs: 4,
        max_examples_per_job: 512,
        max_folds_per_job: 2,
        max_identifier_bytes_per_job: 1024,
        max_pending_work: 4096,
    });
    let id = jobs.submit(data, plan(&FOLDS)).unwrap();

    let journal = PressureJournal::default();
    let control = PressureJournal::default();
    let mut interrupted = Runtime::open(journal.clone(), journal_fixture::profile()).unwrap();
    let mut expected = Runtime::open(control.clone(), journal_fixture::profile()).unwrap();
    let first = journal_fixture::close(0);
    let second = journal_fixture::close(1);
    interrupted.ingest(std::slice::from_ref(&first)).unwrap();
    expected.ingest(&[first, second.clone()]).unwrap();
    let committed_snapshot = interrupted.snapshot();
    journal.reject_next(Operation::Commit, Fault::QueueFull);
    assert!(interrupted.ingest(&[second]).is_err());
    drop(interrupted);

    let mut s = scheduler();
    let first_slice = s
        .request(request("fold-1", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    let old = s.dispatch().unwrap();
    assert_eq!(old.token.resource, first_slice.resource);
    assert_eq!(jobs.advance(), Some(id));
    assert_eq!(jobs.status(id).unwrap().completed_folds, 1);
    let recovery = s
        .request(request("reopen", Priority::Recovery, resources(0, 2, 0, 0)))
        .unwrap();
    let next = s
        .request(request("fold-2", Priority::Research, resources(0, 1, 0, 0)))
        .unwrap();
    assert!(s.dispatch().is_none());
    assert_eq!(jobs.status(id).unwrap().completed_folds, 1);
    assert!(jobs.report(id).is_none());
    s.complete(old.token, Ok(())).unwrap();
    let work = s.dispatch().unwrap();
    assert_eq!(work.token.resource, recovery.resource);

    // Both the committed checkpoint and interrupted durable input are actually reopened.
    let committed = PressureJournal::default();
    let mut committed_runtime =
        Runtime::open(committed.clone(), journal_fixture::profile()).unwrap();
    committed_runtime
        .ingest(&[journal_fixture::close(0)])
        .unwrap();
    drop(committed_runtime);
    let reopened_committed = Runtime::open(committed, journal_fixture::profile()).unwrap();
    assert_eq!(reopened_committed.snapshot(), committed_snapshot);
    let reopened = Runtime::open(journal, journal_fixture::profile()).unwrap();
    assert_eq!(reopened.snapshot(), expected.snapshot());
    assert_eq!(reopened.bar_count(), expected.bar_count());
    assert_eq!(reopened.revision(), expected.revision());
    assert_eq!(
        reopened.pending_alerts(100).unwrap(),
        expected.pending_alerts(100).unwrap()
    );
    assert_eq!(
        reopened.recovery_report(0, 100).unwrap(),
        expected.recovery_report(0, 100).unwrap()
    );

    s.complete(work.token, Ok(())).unwrap();
    let second_slice = s.dispatch().unwrap();
    assert_eq!(second_slice.token.resource, next.resource);
    assert_eq!(jobs.advance(), Some(id));
    s.complete(second_slice.token, Ok(())).unwrap();
    assert_eq!(jobs.status(id).unwrap().phase, Phase::Completed);
    assert_eq!(jobs.report(id), Some(&expected_report));
}
