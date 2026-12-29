//! Every place that refuses a call before anything of it runs gives a
//! definite `refused`, never `unavailable`, which says that the outcome is
//! not known (protocol.md, section 9.1). A refusal is what another worker
//! may answer otherwise, so the call goes on to it, whatever its law; it
//! is never settled; level 2 sees it as `refused`, and level 1, which has
//! no such case, as `unavailable` with a text that says so. A refusal that
//! a run passed up is no longer definite, and is `unavailable`.

use std::time::Duration;

use noxerve_machine::Machine;
use noxerve_placement::View;
use noxerve_placement::balance::LoadConfig;
use noxerve_placement::draw::DrawKey;

use super::*;
use crate::machines::calls::{Calls, How, Input, Output, Own};
use crate::worker::Health;

/// The failure of a call that no worker can take, since this worker alone
/// is in the view, and the call may not run here.
fn no_worker_to_go_to() -> Failure {
    let mut c = Calls::new(DrawKey::derive(b"refusals"), LoadConfig::default());
    let me = 1;
    let mut out = Vec::new();
    let view = View::new(1, [me]);
    c.step(
        Input::View {
            view,
            unwell: Vec::new(),
        },
        &mut out,
    );
    let route = Input::Route {
        how: How {
            order: None,
            here: false,
            request: [5; 16],
            first: 0,
        },
        own: Own {
            me: (me, Health::Serving),
            clock: Duration::ZERO,
        },
        repeat: true,
        deadline: 100,
        now: 0,
    };
    c.step(route, &mut out);
    match out.pop() {
        Some(Output::Fail(_, f)) => f,
        other => panic!("not refused at once, {other:?}"),
    }
}

/// The refusal of a chain of calls in place one call deeper than its
/// bound, of distinct functions, so that none is a cycle.
fn too_deep() -> Failure {
    let mut path = Vec::new();
    for i in 0.. {
        let function = format!("p.f{i}");
        match tasks::chain(&path, &function) {
            Ok(next) => path = next,
            Err(f) => return f,
        }
    }
    unreachable!("a chain has a bound")
}

#[test]
fn every_local_refusal_is_refused() {
    let refusals = [
        ("a worker at its limit", tasks::refused()),
        (
            "a call past its caller's share of the resource table",
            HostError::Busy("the worker's resource table is full".into()).failure(),
        ),
        ("a chain in place deeper than its bound", too_deep()),
        (
            "a worker that leaves its group",
            crate::mesh::leave::refusal(),
        ),
        ("a call with no worker to go to", no_worker_to_go_to()),
        ("a service that lists no worker", kernel::unlisted()),
    ];
    for (site, f) in refusals {
        assert_eq!(f.kind, FailureKind::Refused, "{site}: {f}");
        assert!(!f.settled, "{site}: a refusal is never settled");
        assert!(f.is_retryable(), "{site}: another worker may take it");
        assert!(!f.is_unknown(), "{site}: a refusal is definite");
        assert!(
            matches!(CallFailure::from(f.clone()), CallFailure::Refused(_)),
            "{site}: level 2 sees a refusal"
        );
        assert!(
            matches!(CallError::from(f.clone()), CallError::Unavailable(m) if m.starts_with("refused: ")),
            "{site}: level 1 sees `unavailable` that says it was refused"
        );
    }
}

/// A function or a callable that met a refusal and passes it up has run,
/// and may have changed something. Its caller hears an unknown outcome,
/// never `refused`.
#[test]
fn a_refusal_that_a_run_passes_up_is_unknown() {
    let passed = Failure::from(CallFailure::Refused("worker at its limit".into())).of_run();
    assert_eq!(passed.kind, FailureKind::Unavailable, "{passed}");
    assert!(passed.is_unknown() && passed.message.contains("worker at its limit"));
    let other = Failure::new(FailureKind::Invalid, "not a number");
    assert_eq!(other.clone().of_run(), other);
}
