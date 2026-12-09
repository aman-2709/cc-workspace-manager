//! Tests of the store: the hook state machine (v0.2, per process now), the registry and the
//! resolution between the two (v0.3, REQUIREMENTS.md §22.5–§22.6), the limits, the views.

use super::*;

const A: &str = "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
const B: &str = "1b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
const X: &str = "2b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
const P1: &str = "9a8b7c6d-5e4f-4a3b-8c2d-000000000001";
const P2: &str = "9a8b7c6d-5e4f-4a3b-8c2d-000000000002";

fn report(event: Event, sid: &str) -> Report {
    Report {
        event,
        session_id: sid.into(),
        cwd: "/home/u/dev/p".into(),
        prompt_id: None,
        claude_pid: None,
    }
}

fn with_prompt(event: Event, sid: &str, p: &str) -> Report {
    Report {
        prompt_id: Some(p.into()),
        ..report(event, sid)
    }
}

fn found(pid: u32, start: u64) -> Found {
    Found {
        identity: id(pid, start),
        interactive: true,
    }
}

fn id(pid: u32, start: u64) -> Identity {
    Identity {
        pid,
        start,
        boot_id: "b".into(),
    }
}

/// A file as new as the pass (its modification time clamps to now), so a state starts at the
/// pass's time, as before v0.4.1; [`reg_at`] gives a file its own time.
fn reg(pid: u32, sid: &str, state: Option<State>) -> RegItem {
    reg_at(pid, sid, state, i64::MAX)
}

fn reg_at(pid: u32, sid: &str, state: Option<State>, file_mtime_ns: i64) -> RegItem {
    RegItem {
        found: found(pid, 1),
        session_id: sid.into(),
        cwd: "/home/u/dev/p".into(),
        state,
        file_mtime_ns,
        started_at_ms: 0.0,
    }
}

/// Apply a resolution started now (the latest, so it is never dropped as older).
fn assign(s: &mut Store, results: Vec<(Identity, Result<String, &'static str>)>) -> Vec<String> {
    let (seq, _) = s.cwds();
    s.assign(seq, results)
}

/// Every tracked process in project `p`.
fn assign_all(s: &mut Store, p: &str) {
    let keys = s.identities();
    assign(s, keys.into_iter().map(|k| (k, Ok(p.into()))).collect());
}

fn proc_of(s: &Store, pid: u32) -> &Open {
    s.processes
        .values()
        .find(|o| o.identity.pid == pid)
        .unwrap()
}

const ALIVE: fn(&Identity) -> bool = |_| true;
const GONE: fn(&Identity) -> bool = |_| false;

const ALL_EVENTS: [Event; 11] = [
    Event::SessionStart(Source::Startup),
    Event::SessionStart(Source::Resume),
    Event::SessionStart(Source::Compact),
    Event::UserPromptSubmit,
    Event::Notification(Notice::PermissionPrompt),
    Event::Notification(Notice::IdlePrompt),
    Event::PostToolUse,
    Event::PostToolUseFailure,
    Event::PostToolBatch,
    Event::Stop,
    Event::StopFailure,
];

/// The hook machine's states.
const HOOK_STATES: [State; 4] = [
    State::NeedsApproval,
    State::Working,
    State::Waiting,
    State::Unknown,
];

/// A store with process 10 holding A in hook state `state` (and project `p`).
fn store_in(state: State) -> Store {
    let mut s = Store::default();
    let mut open = Open::new(
        id(10, 1),
        A.into(),
        true,
        "/home/u/dev/p".into(),
        1_000,
        state,
    );
    open.hooked = true;
    s.processes.insert(id(10, 1), open);
    assign_all(&mut s, "p");
    s
}

// ---- the hook state machine (v0.2) ----------------------------------------------------------

/// The table of ARCHITECTURE.md §15: every event in every hook state, and from "not tracked".
#[test]
fn every_event_in_every_state() {
    use State::*;
    let expect = |event: Event, from: Option<State>| -> State {
        match (event, from) {
            (Event::SessionStart(Source::Compact), None) => Unknown,
            (Event::SessionStart(Source::Compact), Some(s)) => s,
            (Event::SessionStart(_), _) => Waiting,
            (Event::UserPromptSubmit, _) => Working,
            (Event::Notification(Notice::PermissionPrompt), _) => NeedsApproval,
            (
                Event::PostToolUse | Event::PostToolUseFailure | Event::PostToolBatch,
                Some(Waiting),
            ) => Waiting,
            (Event::PostToolUse | Event::PostToolUseFailure | Event::PostToolBatch, _) => Working,
            (_, _) => Waiting, // Stop, StopFailure, idle_prompt
        }
    };
    for event in ALL_EVENTS {
        let mut s = Store::default();
        let a = s
            .apply(&report(event, A), &found(10, 1), 5_000, ALIVE)
            .unwrap();
        assert_eq!(
            a.outcome,
            Outcome::Opened(expect(event, None)),
            "{event:?} opens"
        );
        for from in HOOK_STATES {
            let mut s = store_in(from);
            let a = s
                .apply(&report(event, A), &found(10, 1), 9_000, ALIVE)
                .unwrap();
            let to = expect(event, Some(from));
            let want = if to == from {
                Outcome::Unchanged(to)
            } else {
                Outcome::Changed(to)
            };
            assert_eq!(a.outcome, want, "{event:?} in {from:?}");
            assert_eq!(
                a.projects,
                if to == from {
                    vec![]
                } else {
                    vec!["p".to_string()]
                },
                "{event:?} in {from:?}"
            );
            let o = proc_of(&s, 10);
            assert_eq!(o.hook.state, to);
            assert_eq!(
                o.hook.since,
                if to == from { 1 } else { 9 },
                "since moves only with the state"
            );
            assert_eq!(o.shown(), (to, o.hook.since, Provenance::Hook));
        }
    }
    // SessionEnd closes from every state.
    for from in HOOK_STATES {
        let mut s = store_in(from);
        let a = s
            .apply(&report(Event::SessionEnd, A), &found(10, 1), 9_000, ALIVE)
            .unwrap();
        assert_eq!(
            (a.outcome, a.projects, a.persist),
            (
                Outcome::Closed,
                vec!["p".to_string()],
                vec![Persist::Delete(vec![id(10, 1)])]
            )
        );
        assert!(s.is_empty());
    }
}

#[test]
fn events_of_an_older_prompt_change_nothing_and_are_counted() {
    let mut s = Store::default();
    let f = found(10, 1);
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P1),
        &f,
        1_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(proc_of(&s, 10).hook.prompt_id.as_deref(), Some(P1));
    s.apply(&with_prompt(Event::Stop, A, P1), &f, 2_000, ALIVE)
        .unwrap();
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P2),
        &f,
        3_000,
        ALIVE,
    )
    .unwrap();
    let late = with_prompt(Event::Notification(Notice::IdlePrompt), A, P1);
    assert_eq!(
        s.apply(&late, &f, 4_000, ALIVE).unwrap().outcome,
        Outcome::Stale
    );
    assert_eq!(
        (proc_of(&s, 10).hook.state, s.counters.stale),
        (State::Working, 1)
    );
    assert_eq!(
        s.apply(&report(Event::PostToolUse, A), &f, 5_000, ALIVE)
            .unwrap()
            .outcome,
        Outcome::Unchanged(State::Working)
    );
    assert_eq!(
        s.apply(&with_prompt(Event::Stop, A, P2), &f, 6_000, ALIVE)
            .unwrap()
            .outcome,
        Outcome::Changed(State::Waiting)
    );
    // SessionStart is never stale and forgets the prompt id; compact keeps it.
    s.apply(
        &with_prompt(Event::SessionStart(Source::Compact), A, P1),
        &f,
        7_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(proc_of(&s, 10).hook.prompt_id.as_deref(), Some(P2));
    s.apply(
        &with_prompt(Event::SessionStart(Source::Resume), A, P1),
        &f,
        8_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(proc_of(&s, 10).hook.prompt_id, None);
    // SessionEnd of an older prompt still closes.
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P2),
        &f,
        9_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(
        s.apply(&with_prompt(Event::SessionEnd, A, P1), &f, 9_500, ALIVE)
            .unwrap()
            .outcome,
        Outcome::Closed
    );
}

#[test]
fn an_unknown_current_prompt_is_learned_from_the_next_event() {
    let mut s = Store::default();
    // Hooks added during a turn: the first event opens the process with its prompt id.
    s.apply(
        &with_prompt(Event::PostToolUse, A, P1),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(proc_of(&s, 10).hook.prompt_id.as_deref(), Some(P1));
    // Restored (no prompt id): a Stop of P2 is not stale and tells the turn.
    let mut s = Store::default();
    let open = Open::new(id(10, 1), A.into(), true, "/c".into(), 0, State::Working);
    assert!(s.restore(open, 1_000));
    s.apply(
        &with_prompt(Event::Stop, A, P2),
        &found(10, 1),
        2_000,
        ALIVE,
    )
    .unwrap();
    let o = proc_of(&s, 10);
    assert_eq!(
        (o.hook.state, o.hook.prompt_id.as_deref()),
        (State::Waiting, Some(P2))
    );
    assert_eq!(s.counters.stale, 0);
}

fn fact(end: TurnEnd, prompt: Option<&str>, at_ms: i64) -> TurnFact {
    TurnFact {
        end,
        prompt_id: prompt.map(str::to_string),
        at_ms,
    }
}

#[test]
fn a_recorded_end_of_the_current_turn_makes_the_session_wait() {
    for from in [State::Working, State::NeedsApproval] {
        for end in [TurnEnd::Interrupted, TurnEnd::Ended] {
            let mut s = Store::default();
            s.apply(
                &with_prompt(Event::UserPromptSubmit, A, P1),
                &found(10, 1),
                1_000,
                ALIVE,
            )
            .unwrap();
            if from == State::NeedsApproval {
                s.apply(
                    &with_prompt(Event::Notification(Notice::PermissionPrompt), A, P1),
                    &found(10, 1),
                    2_000,
                    ALIVE,
                )
                .unwrap();
            }
            assign_all(&mut s, "p");
            assert_eq!(
                s.apply_fact(A, &fact(end, Some(P1), 2_500), 3_000),
                (FactOutcome::Applied, vec!["p".to_string()])
            );
            let o = proc_of(&s, 10);
            assert_eq!(
                (o.hook.state, o.hook.since, o.hook.source),
                (State::Waiting, 3, Provenance::Recorded)
            );
            assert_eq!(s.counters.session_file_facts, 1);
            assert_eq!(
                s.apply_fact(A, &fact(end, Some(P1), 2_600), 3_100).0,
                FactOutcome::Nothing
            );
        }
    }
    assert_eq!(
        Store::default()
            .apply_fact(A, &fact(TurnEnd::Ended, None, 1), 2)
            .0,
        FactOutcome::Nothing,
        "not open"
    );
}

#[test]
fn a_recorded_end_applies_to_every_process_of_the_session() {
    let mut s = Store::default();
    for pid in [10, 20] {
        s.apply(
            &with_prompt(Event::UserPromptSubmit, A, P1),
            &found(pid, 1),
            1_000,
            ALIVE,
        )
        .unwrap();
    }
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Interrupted, Some(P1), 1_500), 2_000)
            .0,
        FactOutcome::Applied
    );
    assert!(s.processes.values().all(|o| o.hook.state == State::Waiting));
}

#[test]
fn a_recorded_end_of_an_older_turn_changes_nothing() {
    let mut s = Store::default();
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P2),
        &found(10, 1),
        10_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Interrupted, Some(P1), 20_000), 21_000)
            .0,
        FactOutcome::OlderTurn
    );
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Ended, None, 9_999), 21_000)
            .0,
        FactOutcome::OlderTurn
    );
    assert_eq!(proc_of(&s, 10).hook.state, State::Working);
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Ended, None, 10_000), 21_000)
            .0,
        FactOutcome::Applied
    );
}

/// After a restart the current prompt id is not known: the timestamp decides, against the
/// restore time (`unknown` since then).
#[test]
fn after_a_restart_the_record_time_decides() {
    let mut s = Store::default();
    let open = Open::new(
        id(10, 1),
        A.into(),
        true,
        "/c".into(),
        1_000,
        State::Working,
    );
    assert!(s.restore(open, 50_000));
    let o = proc_of(&s, 10);
    assert_eq!(
        (o.hook.state, o.hook.since, o.shown().2),
        (State::Unknown, 50, Provenance::Process)
    );
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Interrupted, Some(P1), 49_000), 51_000)
            .0,
        FactOutcome::OlderTurn
    );
    assert_eq!(
        proc_of(&s, 10).hook.state,
        State::Unknown,
        "unknown stays unknown"
    );
    assert_eq!(
        s.apply_fact(A, &fact(TurnEnd::Interrupted, Some(P1), 50_500), 51_000)
            .0,
        FactOutcome::Applied
    );
    assert_eq!(proc_of(&s, 10).hook.state, State::Waiting);
}

#[test]
fn any_event_opens_an_untracked_process_except_session_end() {
    for event in ALL_EVENTS {
        let mut s = Store::default();
        let a = s
            .apply(&report(event, A), &found(10, 1), 5_000, ALIVE)
            .unwrap();
        assert!(matches!(a.outcome, Outcome::Opened(_)), "{event:?}");
        let [Persist::Put(open)] = a.persist.as_slice() else {
            panic!("{event:?} persists the process")
        };
        assert_eq!(
            (
                open.session_id.as_str(),
                open.opened_at,
                open.first_cwd.as_str(),
                open.hooked
            ),
            (A, 5, "/home/u/dev/p", true)
        );
        assert_eq!(s.open_counts(false).open, 1);
    }
    let mut s = Store::default();
    assert_eq!(
        s.apply(&report(Event::SessionEnd, A), &found(10, 1), 5_000, ALIVE)
            .unwrap()
            .outcome,
        Outcome::Ignored
    );
    assert!(s.is_empty());
}

// ---- processes and sessions (§22.6) ----------------------------------------------------------

/// The same session in a second process (`--continue` in another terminal): a record of its
/// own; the session's state is the most urgent of the two; each ends on its own (v0.2 L1).
#[test]
fn two_processes_may_hold_one_session_each_on_its_own() {
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 5_000, ALIVE)
        .unwrap();
    let a = s
        .apply(
            &report(Event::UserPromptSubmit, A),
            &found(20, 2),
            6_000,
            ALIVE,
        )
        .unwrap();
    assert_eq!(a.outcome, Outcome::Opened(State::Working));
    assert_eq!(s.totals().0, 2);
    assert_eq!(
        s.session_live(A, false).map(|l| l.state),
        Some(State::Working),
        "the most urgent of its processes"
    );
    // The first one's SessionEnd closes only the first.
    let a = s
        .apply(&report(Event::SessionEnd, A), &found(10, 1), 7_000, ALIVE)
        .unwrap();
    assert_eq!(a.outcome, Outcome::Closed);
    assert_eq!(s.identities(), [id(20, 2)]);
    // A process that never held it: ignored while the holder runs.
    let a = s
        .apply(&report(Event::SessionEnd, A), &found(30, 3), 8_000, ALIVE)
        .unwrap();
    assert_eq!(a.outcome, Outcome::OtherProcess);
    assert_eq!(Outcome::OtherProcess.text(), "ignored (another process)");
    // Once the holder is gone, the process that reports for it may end it.
    let a = s
        .apply(&report(Event::SessionEnd, A), &found(30, 3), 9_000, GONE)
        .unwrap();
    assert_eq!(
        (a.outcome, a.persist),
        (Outcome::Closed, vec![Persist::Delete(vec![id(20, 2)])])
    );
    assert!(s.is_empty());
}

/// An event from a new process for a session whose process is gone: the session moves there,
/// keeping its cwd, opening time and current turn.
#[test]
fn a_session_moves_from_a_gone_process_to_the_one_that_reports_for_it() {
    let mut s = Store::default();
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P1),
        &found(10, 1),
        5_000,
        ALIVE,
    )
    .unwrap();
    assign_all(&mut s, "p");
    let mut resumed = with_prompt(Event::Stop, A, P1);
    resumed.cwd = "/other".into();
    let mut f = found(20, 2);
    f.interactive = false;
    let a = s.apply(&resumed, &f, 7_000, GONE).unwrap();
    assert_eq!(a.outcome, Outcome::NewProcess(State::Waiting));
    assert_eq!(a.projects, ["p"]);
    let [Persist::Delete(old), Persist::Put(open)] = a.persist.as_slice() else {
        panic!("{:?}", a.persist)
    };
    assert_eq!(old, &[id(10, 1)]);
    assert_eq!(
        (
            open.identity.pid,
            open.interactive,
            open.first_cwd.as_str(),
            open.opened_at
        ),
        (20, false, "/home/u/dev/p", 5)
    );
    assert_eq!(s.identities(), [id(20, 2)]);
    assert_eq!(s.open_counts(false).hidden_noninteractive, 1);
    // A Stop of an older prompt from the new process is still stale.
    let mut s = Store::default();
    s.apply(
        &with_prompt(Event::UserPromptSubmit, A, P2),
        &found(10, 1),
        5_000,
        ALIVE,
    )
    .unwrap();
    let a = s
        .apply(&with_prompt(Event::Stop, A, P1), &found(20, 2), 6_000, GONE)
        .unwrap();
    assert_eq!(a.outcome, Outcome::NewProcess(State::Working));
    assert_eq!(s.counters.stale, 1);
}

/// One process holds one session (v0.2 L2): `/clear` or `/resume` in a running session ends
/// the session it held and starts the next. A reused pid (another start time) is another
/// process.
#[test]
fn a_process_holds_one_session_at_a_time() {
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 5_000, ALIVE)
        .unwrap();
    s.apply(&report(Event::Stop, B), &found(20, 1), 5_000, ALIVE)
        .unwrap();
    assign(
        &mut s,
        vec![(id(10, 1), Ok("p".into())), (id(20, 1), Ok("q".into()))],
    );
    let a = s
        .apply(
            &report(Event::SessionStart(Source::Clear), X),
            &found(10, 1),
            6_000,
            ALIVE,
        )
        .unwrap();
    assert_eq!(
        (a.outcome, a.replaced.clone(), a.projects.clone()),
        (
            Outcome::Opened(State::Waiting),
            vec![A.to_string()],
            vec!["p".to_string()]
        )
    );
    let o = proc_of(&s, 10);
    assert_eq!(
        (o.session_id.as_str(), o.project.clone()),
        (X, None),
        "to be resolved again"
    );
    // compact, and a SessionStart for the session the process holds, change no session.
    for source in [Source::Compact, Source::Resume] {
        let a = s
            .apply(
                &report(Event::SessionStart(source), X),
                &found(10, 1),
                7_000,
                ALIVE,
            )
            .unwrap();
        assert!(a.replaced.is_empty(), "{source:?}");
    }
    // Any event of another session from the process: it holds that one now.
    let a = s
        .apply(
            &report(Event::UserPromptSubmit, B),
            &found(10, 1),
            8_000,
            ALIVE,
        )
        .unwrap();
    assert_eq!(
        (a.outcome, a.replaced.clone()),
        (Outcome::Opened(State::Working), vec![X.to_string()])
    );
    assert_eq!(s.totals().0, 2, "process 20 keeps B too");
    // A reused pid is another process.
    let a = s
        .apply(&report(Event::Stop, A), &found(10, 9), 9_000, ALIVE)
        .unwrap();
    assert!(a.replaced.is_empty());
    assert_eq!(s.totals().0, 3);
}

/// §22.6: 256 interactive processes and, apart from them, 64 non-interactive ones; the
/// overflow is counted by kind; tracked processes are never refused.
#[test]
fn the_limits_are_per_kind_and_the_overflow_is_counted() {
    let sid = |i: usize| format!("{i:08x}-3d2a-4c5b-9e8f-1a2b3c4d5e6f");
    let mut s = Store::default();
    let pid = |i: usize| u32::try_from(1000 + i).unwrap();
    for i in 0..MAX_NONINTERACTIVE {
        let mut f = found(pid(i), 1);
        f.interactive = false;
        s.apply(&report(Event::Stop, &sid(i)), &f, 5_000, ALIVE)
            .unwrap();
    }
    let mut f = found(pid(MAX_NONINTERACTIVE), 1);
    f.interactive = false;
    assert_eq!(
        s.apply(
            &report(Event::Stop, &sid(MAX_NONINTERACTIVE)),
            &f,
            5_000,
            ALIVE
        ),
        Err(Refusal::Limit),
        "the 65th non-interactive"
    );
    // Interactive processes still have all their room.
    for i in 0..MAX_INTERACTIVE {
        s.apply(
            &report(Event::Stop, &sid(500 + i)),
            &found(pid(500 + i), 1),
            5_000,
            ALIVE,
        )
        .unwrap();
    }
    assert_eq!(
        s.apply(
            &report(Event::Stop, &sid(999)),
            &found(9_999, 1),
            5_000,
            ALIVE
        ),
        Err(Refusal::Limit),
        "the 257th interactive"
    );
    assert_eq!(
        (
            s.counters.limit_interactive,
            s.counters.limit_noninteractive
        ),
        (1, 1)
    );
    // A tracked process is never refused.
    assert_eq!(
        s.apply(
            &report(Event::UserPromptSubmit, &sid(500)),
            &found(pid(500), 1),
            6_000,
            ALIVE
        )
        .unwrap()
        .outcome,
        Outcome::Changed(State::Working)
    );
    // The registry is held to the same limits.
    let a = s.apply_registry(vec![reg(77_777, A, Some(State::Working))], 7_000, ALIVE);
    assert_eq!(a.opened, 0);
    assert_eq!(s.counters.limit_interactive, 2);
    // A restored process too.
    let any = s
        .processes
        .values()
        .find(|o| o.interactive)
        .unwrap()
        .clone();
    let mut other = any.clone();
    other.identity = id(88_888, 1);
    assert!(!s.restore(other, 1), "full");
    assert_eq!(s.clear().0, MAX_INTERACTIVE + MAX_NONINTERACTIVE);
}

/// v0.2 review L8 at the store: results apply in the order their resolutions started.
#[test]
fn resolution_results_apply_only_when_not_older_than_the_last_applied() {
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 1_000, ALIVE)
        .unwrap();
    let (first, _) = s.cwds();
    let (second, _) = s.cwds();
    assert_eq!(second, first + 1);
    assert_eq!(s.assign(second, vec![(id(10, 1), Ok("p".into()))]), ["p"]);
    assert!(
        s.assign(first, vec![(id(10, 1), Err(NOT_REGISTERED))])
            .is_empty(),
        "older: dropped"
    );
    let (third, _) = s.cwds();
    assert_eq!(
        s.assign(third, vec![(id(10, 1), Ok("q".into()))]),
        ["p", "q"]
    );
}

#[test]
fn ranks_group_the_urgent_and_the_working_states() {
    assert_eq!(State::ALL.map(State::rank), [0, 0, 1, 1, 2, 3]);
    assert!(State::ALL
        .iter()
        .all(|s| s.rank() < crate::db::queries::NOT_LIVE));
    let mut sorted = State::ALL;
    sorted.sort();
    assert_eq!(
        sorted,
        State::ALL,
        "the aggregate order: approval before input"
    );
    let mut s = Store::default();
    for (sid, pid, event) in [
        (A, 10, Event::Stop),
        (B, 11, Event::Notification(Notice::PermissionPrompt)),
        (X, 12, Event::UserPromptSubmit),
    ] {
        s.apply(&report(event, sid), &found(pid, 1), 1_000, ALIVE)
            .unwrap();
    }
    assign(
        &mut s,
        vec![
            (id(10, 1), Ok("p".into())),
            (id(11, 1), Ok("p".into())),
            (id(12, 1), Ok("q".into())),
        ],
    );
    assert_eq!(
        s.live_ranks(false).into_iter().collect::<Vec<_>>(),
        [
            ("p".to_string(), State::NeedsApproval),
            ("q".to_string(), State::Working)
        ]
    );
}

#[test]
fn sweep_helpers_close_by_identity() {
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 1_000, ALIVE)
        .unwrap();
    assert_eq!(s.close(&id(10, 2)), None, "another process");
    assert_eq!(s.close(&id(10, 1)), Some((A.to_string(), None, true)));
    assert_eq!(s.close(&id(10, 1)), None, "already closed");
}

// ---- the registry and the resolution between sources (§22.5) -------------------------------

#[test]
fn every_registry_value_maps_to_its_state() {
    use State::*;
    use Status as S;
    use WaitingFor as W;
    let cases = [
        (None, None, None),
        (Some(S::Busy), None, Some(Working)),
        (Some(S::Shell), None, Some(WorkingBackground)),
        (Some(S::Idle), None, Some(Waiting)),
        (
            Some(S::Waiting),
            Some(W::PermissionPrompt),
            Some(NeedsApproval),
        ),
        (
            Some(S::Waiting),
            Some(W::WorkerRequest),
            Some(NeedsApproval),
        ),
        (
            Some(S::Waiting),
            Some(W::SandboxRequest),
            Some(NeedsApproval),
        ),
        (Some(S::Waiting), Some(W::InputNeeded), Some(NeedsInput)),
        (Some(S::Waiting), Some(W::DialogOpen), Some(NeedsInput)),
        (Some(S::Waiting), Some(W::Other), Some(Unknown)),
        (Some(S::Waiting), None, Some(Unknown)),
        (Some(S::Other), None, Some(Unknown)),
    ];
    for (status, waiting, want) in cases {
        assert_eq!(
            registry_state(status, waiting),
            want,
            "{status:?} {waiting:?}"
        );
    }
}

/// Every registry state (no file, a file without a status yet, each status) with every hook
/// state: the registry's wins while it has a status; otherwise the hook state applies.
#[test]
fn the_resolution_table() {
    let registry_states: [Option<Option<State>>; 8] = [
        None,
        Some(None),
        Some(Some(State::NeedsApproval)),
        Some(Some(State::NeedsInput)),
        Some(Some(State::Working)),
        Some(Some(State::WorkingBackground)),
        Some(Some(State::Waiting)),
        Some(Some(State::Unknown)),
    ];
    for r in registry_states {
        for (hook_state, hook_source) in [
            (State::NeedsApproval, Provenance::Hook),
            (State::Working, Provenance::Hook),
            (State::Waiting, Provenance::Recorded),
            (State::Unknown, Provenance::Process),
        ] {
            let mut o = Open::new(id(10, 1), A.into(), true, "/c".into(), 1_000, hook_state);
            o.hook.source = hook_source;
            o.registry = r.map(|state| RegPart {
                state,
                since: 7,
                since_at_least: false,
                file_mtime_ns: 0,
                file_session: A.into(),
            });
            let want = match r {
                Some(Some(state)) => (state, 7, Provenance::Reported),
                _ => (hook_state, 1, hook_source),
            };
            assert_eq!(o.shown(), want, "registry {r:?}, hook {hook_state:?}");
        }
    }
}

/// G1 (REQUIREMENTS.md §22.1): an approval leaves no hook trace until the tool ends, but the
/// registry says "busy" at once; a hook event never overrides the registry.
#[test]
fn an_approval_shows_working_at_once_from_the_registry() {
    let mut s = Store::default();
    s.apply(
        &report(Event::UserPromptSubmit, A),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 1_100, ALIVE);
    // The dialog: both sources agree (the hook 6 s later).
    s.apply_registry(vec![reg(10, A, Some(State::NeedsApproval))], 2_000, ALIVE);
    s.apply(
        &report(Event::Notification(Notice::PermissionPrompt), A),
        &found(10, 1),
        8_000,
        ALIVE,
    )
    .unwrap();
    assert_eq!(proc_of(&s, 10).shown().0, State::NeedsApproval);
    // Approved: the registry is busy; the hook state still says needs approval.
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 20_000, ALIVE);
    let o = proc_of(&s, 10);
    assert_eq!(o.hook.state, State::NeedsApproval);
    assert_eq!(o.shown(), (State::Working, 20, Provenance::Reported));
}

/// G2: a subagent's dialog (hooks ignore subagent tool events) is reported by the registry.
#[test]
fn a_subagent_dialog_and_its_approval_come_from_the_registry() {
    let mut s = Store::default();
    s.apply(
        &report(Event::UserPromptSubmit, A),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::NeedsApproval))], 2_000, ALIVE);
    assert_eq!(proc_of(&s, 10).shown().0, State::NeedsApproval);
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 3_000, ALIVE);
    assert_eq!(proc_of(&s, 10).shown().0, State::Working);
}

/// G3: a Stop hook of the user's own keeps Claude working; ccwm's Stop hook already fired, but
/// the registry still says busy.
#[test]
fn a_stop_hook_that_continues_shows_working() {
    let mut s = Store::default();
    s.apply(
        &report(Event::UserPromptSubmit, A),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 1_100, ALIVE);
    s.apply(&report(Event::Stop, A), &found(10, 1), 5_000, ALIVE)
        .unwrap();
    let o = proc_of(&s, 10);
    assert_eq!(
        (o.hook.state, o.shown().0),
        (State::Waiting, State::Working)
    );
    assert_eq!(s.counters.disagreements, 1, "counted for debugging");
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 9_000, ALIVE);
    assert_eq!(proc_of(&s, 10).shown().0, State::Waiting);
}

/// G4: after a restart a persisted process is unknown — until the registry is read, which
/// happens before the API serves.
#[test]
fn after_a_restart_the_registry_gives_the_state_at_once() {
    let mut s = Store::default();
    let open = Open::new(
        id(10, 1),
        A.into(),
        true,
        "/c".into(),
        1_000,
        State::Working,
    );
    assert!(s.restore(open, 50_000));
    assert_eq!(proc_of(&s, 10).shown().0, State::Unknown);
    let a = s.apply_registry(vec![reg(10, A, Some(State::NeedsInput))], 50_000, ALIVE);
    assert_eq!(a.opened, 0, "the restored process, not a new one");
    assert_eq!(
        proc_of(&s, 10).shown(),
        (State::NeedsInput, 50, Provenance::Reported)
    );
}

/// G5: no hooks at all — the registry opens the process, resolves its project, shows its
/// state; the process is not persisted (read again at start), only its state's start (§24.1).
#[test]
fn without_hooks_the_registry_alone_tracks_the_process() {
    let mut s = Store::default();
    let a = s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 1_000, ALIVE);
    assert_eq!((a.opened, a.resolve), (1, true));
    assert!(
        matches!(&a.persist[..], [Persist::RegPut(st)] if st.state == State::Waiting && st.since == 1),
        "{:?}",
        a.persist
    );
    let o = proc_of(&s, 10);
    assert_eq!(
        (o.session_id.as_str(), o.hooked, o.shown()),
        (A, false, (State::Waiting, 1, Provenance::Reported))
    );
    // A file without a status yet (just registered): open, unknown.
    let mut s = Store::default();
    s.apply_registry(vec![reg(10, A, None)], 1_000, ALIVE);
    assert_eq!(
        proc_of(&s, 10).shown(),
        (State::Unknown, 1, Provenance::Process)
    );
    // A first hook event persists it.
    let a = s
        .apply(
            &report(Event::UserPromptSubmit, A),
            &found(10, 1),
            2_000,
            ALIVE,
        )
        .unwrap();
    assert!(matches!(a.persist.as_slice(), [Persist::Put(o)] if o.hooked));
}

/// G6: a lost hook event changes nothing where the registry decides.
#[test]
fn a_lost_hook_event_does_not_matter_with_the_registry() {
    let mut s = Store::default();
    s.apply(
        &report(Event::UserPromptSubmit, A),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 1_100, ALIVE);
    // The Stop hook is lost; the registry says idle.
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 9_000, ALIVE);
    assert_eq!(proc_of(&s, 10).shown().0, State::Waiting);
}

#[test]
fn a_file_gone_while_its_process_runs_leaves_the_hook_state_and_a_gone_process_closes() {
    let mut s = Store::default();
    s.apply(
        &report(Event::UserPromptSubmit, A),
        &found(10, 1),
        1_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 2_000, ALIVE);
    let a = s.apply_registry(vec![], 3_000, ALIVE);
    assert_eq!(a.closed, 0);
    assert_eq!(
        proc_of(&s, 10).shown(),
        (State::Working, 1, Provenance::Hook)
    );
    // A registry-only process whose file is gone with its process: closed.
    s.apply_registry(vec![reg(20, B, Some(State::Waiting))], 4_000, ALIVE);
    let a = s.apply_registry(vec![], 5_000, |k: &Identity| k.pid != 20);
    assert_eq!(a.closed, 1);
    assert_eq!(
        a.persist,
        [Persist::Delete(vec![id(20, 1)])],
        "the process was never persisted; its stored start goes"
    );
    assert_eq!(s.identities(), [id(10, 1)]);
    // The log names what happened.
    let log: Vec<String> = s.log_entries().into_iter().map(|e| e.outcome).collect();
    assert!(log.contains(&"registry: file gone".to_string()), "{log:?}");
    assert!(log.contains(&"closed: process gone".to_string()), "{log:?}");
}

#[test]
fn clear_in_place_switches_the_session_from_the_file() {
    let mut s = Store::default();
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 1_000, ALIVE);
    assign_all(&mut s, "p");
    let a = s.apply_registry(vec![reg(10, B, Some(State::Waiting))], 2_000, ALIVE);
    assert!(a.resolve);
    assert_eq!(a.projects, ["p"]);
    let o = proc_of(&s, 10);
    assert_eq!((o.session_id.as_str(), o.project.clone()), (B, None));
    // A hook's SessionStart for the new session got there first: the unchanged file does not
    // switch it back.
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 1_000, ALIVE)
        .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 1_100, ALIVE);
    s.apply(
        &report(Event::SessionStart(Source::Clear), B),
        &found(10, 1),
        2_000,
        ALIVE,
    )
    .unwrap();
    s.apply_registry(vec![reg(10, A, Some(State::Waiting))], 2_010, ALIVE);
    assert_eq!(
        proc_of(&s, 10).session_id,
        B,
        "the stale file does not undo it"
    );
    s.apply_registry(vec![reg(10, B, Some(State::Waiting))], 2_100, ALIVE);
    assert_eq!(proc_of(&s, 10).session_id, B);
}

#[test]
fn a_state_lasts_as_long_as_its_source_says_so() {
    let mut s = Store::default();
    s.apply_registry(vec![reg(10, A, Some(State::Working))], 1_000, ALIVE);
    // Hours later, the same state: no timeout, the time it was entered stays.
    for h in 1..=10 {
        s.apply_registry(
            vec![reg(10, A, Some(State::Working))],
            1_000 + h * 3_600_000,
            ALIVE,
        );
    }
    assert_eq!(
        proc_of(&s, 10).shown(),
        (State::Working, 1, Provenance::Reported)
    );
}

/// A process with a registry state since `since_ms`, assigned to `project`.
fn add_reported(
    s: &mut Store,
    pid: u32,
    state: State,
    since_ms: i64,
    project: &str,
    interactive: bool,
) {
    let mut o = Open::new(
        id(pid, 1),
        format!("{pid:08x}-3d2a-4c5b-9e8f-1a2b3c4d5e6f"),
        interactive,
        "/c".into(),
        since_ms,
        State::Unknown,
    );
    o.registry = Some(RegPart {
        state: Some(state),
        since: since_ms / 1000,
        since_at_least: false,
        file_mtime_ns: 0,
        file_session: o.session_id.clone(),
    });
    s.processes.insert(id(pid, 1), o);
    assign(s, vec![(id(pid, 1), Ok(project.into()))]);
}

#[test]
fn a_background_task_counts_from_the_earliest_entry_whatever_state_leads() {
    let mut s = Store::default();
    add_reported(&mut s, 1, State::WorkingBackground, 95_000, "u", true);
    add_reported(&mut s, 2, State::WorkingBackground, 90_000, "u", true);
    add_reported(&mut s, 3, State::Working, 99_000, "u", true);
    add_reported(&mut s, 4, State::WorkingBackground, 10_000, "u", false); // `-p`: hidden
    let u = s.live("u", false).unwrap();
    assert_eq!(
        (
            u.state,
            u.working,
            u.working_background,
            u.working_background_since,
            u.since
        ),
        (State::Working, 1, 2, Some(90), None)
    );
    assert_eq!(
        s.live("u", true).unwrap().working_background_since,
        Some(10),
        "shown: the non-interactive one is the earliest"
    );
}

#[test]
fn the_aggregate_counts_and_filters_shown_processes() {
    let mut s = Store::default();
    let add = add_reported;
    add(&mut s, 1, State::Working, 10_000, "p", true);
    add(&mut s, 2, State::NeedsApproval, 30_000, "p", true);
    add(&mut s, 3, State::NeedsApproval, 20_000, "p", true);
    add(&mut s, 4, State::Waiting, 40_000, "q", true);
    add(&mut s, 5, State::Unknown, 50_000, "r", true);
    add(&mut s, 6, State::Working, 60_000, "s", false); // `-p`: hidden
    add(&mut s, 7, State::Waiting, 70_000, "q", true);
    add(&mut s, 8, State::NeedsInput, 80_000, "t", true);
    add(&mut s, 9, State::WorkingBackground, 90_000, "u", true);
    let p = s.live("p", false).unwrap();
    assert_eq!(
        (
            p.state,
            p.sessions,
            p.needs_approval,
            p.working,
            p.since,
            p.needs_approval_since,
            p.provenance
        ),
        (
            State::NeedsApproval,
            3,
            2,
            1,
            None,
            Some(20),
            Provenance::Reported
        )
    );
    let q = s.live("q", false).unwrap();
    assert_eq!((q.state, q.waiting, q.since), (State::Waiting, 2, None));
    assert_eq!(
        s.live("r", false).unwrap().since,
        Some(50),
        "one process: since"
    );
    assert_eq!(s.live("s", false), None, "hidden");
    assert_eq!(s.live("s", true).unwrap().state, State::Working);
    let t = s.live("t", false).unwrap();
    assert_eq!(
        (t.state, t.needs_input, t.needs_input_since),
        (State::NeedsInput, 1, Some(80))
    );
    let u = s.live("u", false).unwrap();
    assert_eq!(
        (u.state, u.working_background, u.working_background_since),
        (State::WorkingBackground, 1, Some(90))
    );
    assert_eq!(
        (p.working_background_since, t.working_background_since),
        (None, None),
        "none without a background task"
    );
    assert_eq!(s.live("nothing", true), None);
    assert_eq!(
        s.projects_matching(LiveFilter::WaitingForMe, false),
        ["p", "q", "t"],
        "needs input is waiting for me"
    );
    assert_eq!(s.projects_matching(LiveFilter::Working, false), ["p", "u"]);
    assert_eq!(
        s.projects_matching(LiveFilter::Working, true),
        ["p", "s", "u"]
    );
    assert_eq!(
        s.projects_matching(LiveFilter::Open, false),
        ["p", "q", "r", "t", "u"]
    );
    assert_eq!(s.noninteractive_projects(), ["s"]);
    let c = s.open_counts(false);
    assert_eq!(
        (
            c.open,
            c.needs_approval,
            c.needs_input,
            c.working,
            c.working_background,
            c.waiting,
            c.unknown,
            c.hidden_noninteractive
        ),
        (8, 2, 1, 1, 1, 2, 1, 1)
    );
    assert_eq!(
        s.session_live("00000006-3d2a-4c5b-9e8f-1a2b3c4d5e6f", false),
        None
    );
    assert_eq!(
        s.session_live("00000002-3d2a-4c5b-9e8f-1a2b3c4d5e6f", false),
        Some(SessionLive {
            state: State::NeedsApproval,
            since: 30,
            provenance: Provenance::Reported,
            since_at_least: false,
        })
    );
    for f in LiveFilter::ALL {
        let name = match f {
            LiveFilter::WaitingForMe => "waiting",
            LiveFilter::Working => "working",
            LiveFilter::Open => "open",
        };
        assert_eq!(LiveFilter::parse(name), Some(f));
    }
    assert_eq!(LiveFilter::parse("needs_approval"), None);
}

#[test]
fn assignment_moves_processes_between_projects_and_counts_the_unassigned() {
    let mut s = Store::default();
    s.apply(&report(Event::Stop, A), &found(10, 1), 1_000, ALIVE)
        .unwrap();
    s.apply(&report(Event::Stop, B), &found(11, 1), 1_000, ALIVE)
        .unwrap();
    assert_eq!(s.cwds().1.len(), 2);
    assert_eq!(
        assign(
            &mut s,
            vec![
                (id(10, 1), Ok("p".into())),
                (id(11, 1), Err(NOT_REGISTERED))
            ]
        ),
        ["p"]
    );
    assert_eq!(
        s.open_counts(false).unassigned.get(NOT_REGISTERED),
        Some(&1)
    );
    assert_eq!(
        assign(
            &mut s,
            vec![(id(10, 1), Ok("q".into())), (id(11, 1), Ok("q".into()))]
        ),
        ["p", "q"]
    );
    assert!(s.open_counts(false).unassigned.is_empty());
    assert_eq!(
        assign(&mut s, vec![(id(10, 1), Ok("q".into()))]),
        Vec::<String>::new(),
        "no change"
    );
    assert_eq!(
        assign(&mut s, vec![(id(99, 1), Ok("x".into()))]),
        Vec::<String>::new(),
        "closed meanwhile"
    );
    let a = s
        .apply(
            &report(Event::UserPromptSubmit, A),
            &found(10, 1),
            2_000,
            ALIVE,
        )
        .unwrap();
    assert_eq!(a.projects, ["q"]);
    let (n, projects) = s.clear();
    assert_eq!((n, projects.len()), (2, 2));
}

#[test]
fn counters_and_the_log_keep_the_newest_entries() {
    let mut s = Store::default();
    s.received(10);
    s.received(12);
    s.refused(Refusal::PidMismatch);
    s.refused(Refusal::Malformed);
    s.refused(Refusal::Malformed);
    s.refused(Refusal::ClientGone);
    let c = s.counters();
    assert_eq!((c.received, c.last_event_at), (2, Some(12)));
    let json = serde_json::to_value(&c.refused).unwrap();
    assert_eq!(
        Refusal::ALL.map(|r| json[r.as_str()].as_u64()),
        [Some(2), Some(0), Some(1), Some(0), Some(1)]
    );
    assert_eq!(json.as_object().unwrap().len(), Refusal::ALL.len());
    for i in 0..(LOG_SIZE + 3) {
        s.log(
            i as i64,
            Some(Event::Notification(Notice::IdlePrompt)),
            None,
            Some(A.into()),
            Some(true),
            "x".into(),
        );
    }
    s.log(1, None, None, None, None, "closed: process gone".into());
    let log = s.log_entries();
    assert_eq!(log.len(), LOG_SIZE);
    assert_eq!(log[0].seq, 5, "the oldest four dropped");
    assert_eq!(
        (log[0].event, log[0].detail),
        (Some("Notification"), Some("idle_prompt"))
    );
    assert_eq!(log.last().unwrap().event, None);
}

#[test]
fn outcome_and_fact_texts() {
    assert_eq!(Outcome::Opened(State::Waiting).text(), "opened: waiting");
    assert_eq!(
        Outcome::Changed(State::NeedsApproval).text(),
        "→ needs_approval"
    );
    assert_eq!(
        Outcome::Unchanged(State::Working).text(),
        "unchanged: working"
    );
    assert_eq!(
        fact_text(&fact(TurnEnd::Interrupted, None, 1), FactOutcome::Applied),
        "interrupted (session file): → waiting"
    );
    assert_eq!(
        fact_text(&fact(TurnEnd::Ended, None, 1), FactOutcome::OlderTurn),
        "turn ended (session file): an older turn, ignored"
    );
    assert_eq!(State::NeedsInput.as_str(), "needs_input");
    assert_eq!(State::WorkingBackground.as_str(), "working_background");
}

#[test]
fn debug_output_never_shows_the_cwd() {
    let open = Open::new(
        id(10, 1),
        A.into(),
        true,
        "/home/u/SECRET-PROJECT".into(),
        1_000,
        State::Working,
    );
    let shown = format!("{open:?} {:?}", Persist::Put(Box::new(open.clone())));
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.contains("<22 bytes>"), "{shown}");
}

/// The step 0 timeline (tests/fixtures/registry/2.1.332/replay/step0.jsonl) through the
/// registry path alone (no hooks): after each event every process shows the state the
/// fixture expects; a killed process (its file left behind, its process gone) closes.
#[test]
fn the_step_0_timeline_shows_the_expected_states() {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/registry/2.1.332/replay/step0.jsonl"),
    )
    .unwrap();
    let mut lines = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
    let sessions = lines.next().unwrap()["sessions"].clone();
    let pid_of = |p: &str| 5000 + u32::try_from("BCPGKN".find(p).unwrap()).unwrap();
    // The files present now (pid → item), and the processes that are gone.
    let mut files: BTreeMap<u32, RegItem> = BTreeMap::new();
    let mut dead: HashSet<u32> = HashSet::new();
    let mut s = Store::default();
    let mut checked = 0;
    for ev in lines {
        let proc = ev["proc"].as_str().unwrap();
        let pid = pid_of(proc);
        let t_ms = (ev["t"].as_f64().unwrap() * 1000.0) as i64;
        match ev["op"].as_str().unwrap() {
            "write" => {
                let status = ev
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(|v| serde_json::from_value::<String>(v.into()).unwrap());
                let entry_status = status.as_deref().map(|v| match v {
                    "busy" => Status::Busy,
                    "idle" => Status::Idle,
                    "waiting" => Status::Waiting,
                    "shell" => Status::Shell,
                    _ => Status::Other,
                });
                let waiting = ev
                    .get("waitingFor")
                    .and_then(|v| v.as_str())
                    .map(|w| match w {
                        "permission prompt" => WaitingFor::PermissionPrompt,
                        "input needed" => WaitingFor::InputNeeded,
                        _ => WaitingFor::Other,
                    });
                let mut f = found(pid, 1);
                f.interactive = ev.get("entrypoint").and_then(|v| v.as_str()) != Some("sdk-cli");
                files.insert(
                    pid,
                    RegItem {
                        found: f,
                        session_id: sessions[ev["session"].as_str().unwrap()]
                            .as_str()
                            .unwrap()
                            .into(),
                        cwd: "/home/synthetic/project".into(),
                        state: registry_state(entry_status, waiting),
                        file_mtime_ns: i64::MAX,
                        started_at_ms: 0.0,
                    },
                );
            }
            "remove" => {
                files.remove(&pid);
                dead.insert(pid); // a normal exit removes the file, then the process ends
            }
            "kill" => {
                dead.insert(pid);
            }
            other => panic!("{other}"),
        }
        // A pass: the files whose process is recognized (a dead process's file is not).
        let items: Vec<RegItem> = files
            .values()
            .filter(|i| !dead.contains(&i.found.identity.pid))
            .cloned()
            .collect();
        s.apply_registry(items, t_ms, |k: &Identity| !dead.contains(&k.pid));
        let expect = ev["expect"].as_str().unwrap();
        let shown = s
            .processes
            .values()
            .find(|o| o.identity.pid == pid)
            .map(|o| o.shown().0.as_str());
        if expect == "closed" {
            assert_eq!(shown, None, "{ev}");
        } else {
            assert_eq!(shown, Some(expect), "{ev}");
        }
        checked += 1;
    }
    assert_eq!(checked, 67);
}

// ---- v0.4.1 review minors (REQUIREMENTS.md §24.1) ----------------------------------------------

/// A project's `since_at_least` comes from the times it reports: a lower bound on a process
/// whose time the aggregate leaves out (a Working one) does not mark an exact "Needs approval".
#[test]
fn the_aggregate_marks_only_the_times_it_reports_as_lower_bounds() {
    let mut s = Store::default();
    // The first pass: both lower bounds. Then 20 is approved again while running: exact.
    s.apply_registry(
        vec![
            reg(10, A, Some(State::Working)),
            reg(20, B, Some(State::NeedsApproval)),
        ],
        1_000_000,
        ALIVE,
    );
    s.apply_registry(
        vec![
            reg(10, A, Some(State::Working)),
            reg(20, B, Some(State::Working)),
        ],
        1_001_000,
        ALIVE,
    );
    s.apply_registry(
        vec![
            reg(10, A, Some(State::Working)),
            reg(20, B, Some(State::NeedsApproval)),
        ],
        1_002_000,
        ALIVE,
    );
    assign(
        &mut s,
        vec![(id(10, 1), Ok("p".into())), (id(20, 1), Ok("p".into()))],
    );
    let v = s.live("p", true).unwrap();
    assert_eq!(v.needs_approval_since, Some(1_002));
    assert!(
        !v.since_at_least,
        "the Working process's lower bound is not reported"
    );
    // With the approval itself only a lower bound, it is marked.
    let mut s = Store::default();
    s.apply_registry(
        vec![reg(20, B, Some(State::NeedsApproval))],
        1_000_000,
        ALIVE,
    );
    assign(&mut s, vec![(id(20, 1), Ok("p".into()))]);
    assert!(s.live("p", true).unwrap().since_at_least);
}

/// A stored start later than now (the clock went back between runs) is clamped to now, and is
/// then only a lower bound.
#[test]
fn a_stored_start_after_now_is_clamped_and_a_lower_bound() {
    let mut s = Store::default();
    s.load_starts(vec![StoredStart {
        identity: id(10, 1),
        state: State::NeedsApproval,
        since: 5_000,
        since_at_least: false,
        file_mtime_ns: 900_000_000_000,
    }]);
    s.apply_registry(
        vec![reg_at(10, A, Some(State::NeedsApproval), 900_000_000_000)],
        1_000_000,
        ALIVE,
    );
    let o = proc_of(&s, 10);
    assert_eq!((o.shown().1, o.shown_at_least()), (1_000, true));
}

/// A lower bound later than an exact time of the same state can still hide an earlier start:
/// the reported time is then only a lower bound too (second review, finding 4).
#[test]
fn a_later_lower_bound_of_the_same_state_marks_the_reported_time() {
    let mut s = Store::default();
    // 10: an exact stored start at 900 (its file unchanged); 20: first seen now, a lower bound at
    // its file's time, 950 (it may have waited since before 900).
    s.load_starts(vec![StoredStart {
        identity: id(10, 1),
        state: State::NeedsApproval,
        since: 900,
        since_at_least: false,
        file_mtime_ns: 800_000_000_000,
    }]);
    s.apply_registry(
        vec![
            reg_at(10, A, Some(State::NeedsApproval), 800_000_000_000),
            reg_at(20, B, Some(State::NeedsApproval), 950_000_000_000),
        ],
        1_000_000,
        ALIVE,
    );
    assign(
        &mut s,
        vec![(id(10, 1), Ok("p".into())), (id(20, 1), Ok("p".into()))],
    );
    assert_eq!(
        (
            proc_of(&s, 10).shown_at_least(),
            proc_of(&s, 20).shown_at_least()
        ),
        (false, true),
        "control: one exact, one a lower bound"
    );
    let v = s.live("p", true).unwrap();
    assert_eq!(v.needs_approval_since, Some(900));
    assert!(v.since_at_least, "20 may have waited longer than 900");
}
