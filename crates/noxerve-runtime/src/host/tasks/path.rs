//! The path of a call in place, which names the functions and the
//! callables of the chain of calls and invocations it ends on this worker.
//! A call or an invocation that would come back to one of them, or go too
//! deep, is refused by it. An invocation is one more step of the chain, as a call is.

use crate::wire::Failure;

/// How deep a chain of calls in place may be, in functions and
/// invocations.
pub(crate) const DEPTH: usize = 16;

/// How the path names an invocation of the callable `local_id`.
pub(crate) fn invocation(local_id: u64) -> String {
    format!("callables.invoke:{local_id}")
}

tokio::task_local! {
    /// The path of the call whose calls the current task sends, which a
    /// call that runs in place extends with its own function.
    static PATH: Vec<String>;
}

/// The path of the call whose calls the current task sends, if it runs on
/// behalf of a hosted call.
pub(crate) fn in_place_path() -> Vec<String> {
    PATH.try_with(Clone::clone).unwrap_or_default()
}

/// Runs `f` as the calls of a call whose path is `path`.
pub(in crate::host) async fn with_path<F: Future>(path: Vec<String>, f: F) -> F::Output {
    PATH.scope(path, f).await
}

/// The path of a call of `function` that arrives in place after `path`,
/// or the refusal of a call that would come back to a function on it, or
/// go deeper than [`DEPTH`].
pub(crate) fn chain(path: &[String], function: &str) -> Result<Vec<String>, Failure> {
    let mut next = path.to_vec();
    next.push(function.to_string());
    if path.iter().any(|f| f == function) {
        return Err(Failure::cycle(next));
    }
    if path.len() >= DEPTH {
        return Err(Failure::refused(format!(
            "a chain of calls and invocations in place is at most {DEPTH} deep"
        )));
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(fs: &[&str]) -> Vec<String> {
        fs.iter().map(|f| f.to_string()).collect()
    }

    #[test]
    fn a_call_that_comes_back_in_place_is_a_cycle_with_its_path() {
        let refused = chain(&path(&["p.f", "p.g"]), "p.f").unwrap_err();
        assert_eq!(
            refused.local,
            Some(crate::wire::Local::Cycle(path(&["p.f", "p.g", "p.f"])))
        );
        assert_eq!(
            chain(&path(&["p.f"]), "p.g").unwrap(),
            path(&["p.f", "p.g"])
        );
    }

    #[test]
    fn an_invocation_is_a_step_of_the_chain_as_a_call_is() {
        let refused = chain(&path(&["p.f", &invocation(5)]), "p.f").unwrap_err();
        assert!(matches!(refused.local, Some(crate::wire::Local::Cycle(_))));
        let refused = chain(&path(&["p.f", &invocation(5), "p.g"]), &invocation(5));
        assert!(matches!(
            refused.unwrap_err().local,
            Some(crate::wire::Local::Cycle(_))
        ));
        let deep: Vec<String> = (0..DEPTH as u64).map(invocation).collect();
        let refused = chain(&deep, "p.last").unwrap_err();
        assert!(matches!(
            refused.local,
            Some(crate::wire::Local::Refused(_))
        ));
    }

    #[test]
    fn a_chain_in_place_deeper_than_its_bound_is_refused() {
        let deep: Vec<String> = (0..DEPTH).map(|i| format!("p.f{i}")).collect();
        let refused = chain(&deep, "p.last").unwrap_err();
        assert!(matches!(
            refused.local,
            Some(crate::wire::Local::Refused(_))
        ));
        assert!(chain(&deep[1..], "p.last").is_ok());
    }
}
