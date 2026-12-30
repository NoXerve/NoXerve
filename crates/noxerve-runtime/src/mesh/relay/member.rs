//! Calls to one member of the group, by its worker id, and the callables
//! in their arguments, as each send of a call takes them.

use noxerve_placement::tries::Attempts;

use super::*;

impl Mesh {
    /// Calls `function` on worker `target` of this service, with no key.
    /// If the link is relayed and a relay fails during the call, a
    /// function whose law allows it (`repeat`) is called again through the
    /// next relay; a `once` function is not. `sent` is set as soon as the
    /// call goes out on a link: until then it has surely not run. Once a
    /// send went out and gave no answer, a later failure that says only
    /// that the worker ran nothing of it is not the call's, which fails as
    /// not known ([`calls::Tried`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_member(
        self: &Arc<Self>,
        target: WorkerId,
        function: &str,
        args: Vec<Value>,
        handles: impl Into<Callables>,
        presenting: Option<&crate::credentials::Presenting>,
        deadline: Deadline,
        repeat: bool,
        pedigree: Option<&crate::pedigree::Pedigree>,
        sent: &mut bool,
    ) -> Answer {
        let mut handles = handles.into();
        let (mut attempts, mut tried) = (Attempts::default(), calls::Tried::default());
        loop {
            let link = match self.driver.within(deadline, self.member_link(target)).await {
                Ok(Ok(link)) => link,
                Ok(Err(f)) => return tried.answer(Err(f)),
                Err(_) => {
                    return tried.answer(Err(Failure::new(
                        FailureKind::Timeout,
                        format!("the deadline passed before a link to worker {target} opened"),
                    )));
                }
            };
            *sent = true;
            let again = repeat && link.relayed && attempts.counted() + 1 < RELAY_TRIES;
            let these = handles.take(!again);
            attempts.send(target);
            tried.sent(target);
            let answer = link
                .call(
                    function,
                    args.clone(),
                    these,
                    None,
                    presenting,
                    deadline,
                    repeat,
                    pedigree,
                )
                .await;
            let said = calls::said(true, answer.as_ref().err());
            attempts.ended(said);
            tried.attempted(target, true, answer.as_ref().err());
            // Only a relay that failed under the call is left for another.
            let unavailable = answer
                .as_ref()
                .is_err_and(|f| f.kind == FailureKind::Unavailable);
            let relay_failed = unavailable && link.relayed && link.is_closed();
            if !(again && relay_failed && attempts.goes_on(said, repeat, RELAY_TRIES))
                || self.driver.passed(deadline)
            {
                return tried.answer(answer);
            }
        }
    }
}

/// The callables in a call's arguments, as each send of it takes them.
/// Copies are made only for a send that goes out.
pub(crate) enum Callables {
    /// The call's own, which its last send takes, and any before it copies.
    Own(Option<Vec<Handle>>),
    /// Another's, which every send copies.
    Copies(Arc<[Handle]>),
}

impl From<Vec<Handle>> for Callables {
    fn from(handles: Vec<Handle>) -> Self {
        Callables::Own(Some(handles))
    }
}

impl Callables {
    /// What one send takes, the `last` or another.
    pub(crate) fn take(&mut self, last: bool) -> Vec<Handle> {
        match self {
            Callables::Own(own) if last => own.take().unwrap_or_default(),
            Callables::Own(own) => own.iter().flatten().map(Handle::duplicate).collect(),
            Callables::Copies(of) => of.iter().map(Handle::duplicate).collect(),
        }
    }
}
