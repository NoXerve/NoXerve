//! The call tree that an invocation belongs to.

use super::*;
use crate::pedigree::{self, Pedigree};

/// Adds the functions of these tests: `w.lend` lends a callable that calls
/// `w.once`, and `w.through` invokes a callable twice. Each notes the call
/// it is run as.
pub(super) fn add(functions: Functions, ledger: &Arc<Mutex<Ledger>>) -> Functions {
    let (lent, through) = (ledger.clone(), ledger.clone());
    functions
        .add("w.lend", move |req| {
            let ledger = lent.clone();
            async move {
                let callable = req.worker.callable(move |req| {
                    let ledger = ledger.clone();
                    async move {
                        note(&ledger, "callable");
                        let order = vec![Value::Text("lent".into())];
                        req.worker
                            .call(req.worker.id(), "w.once", order, vec![])
                            .await
                    }
                })?;
                Ok(Reply::callable(callable))
            }
        })
        .add("w.through", move |req| {
            let ledger = through.clone();
            async move {
                note(&ledger, "through");
                for _ in 0..2 {
                    let callable = req.callable(0)?;
                    req.worker.invoke(&callable, Value::Null, vec![]).await?;
                }
                Ok(Reply::new(Value::Null))
            }
        })
}

fn note(ledger: &Mutex<Ledger>, what: &'static str) {
    let run_as = pedigree::current().expect("a call has its pedigree");
    ledger.lock().unwrap().run_as.push((what, run_as));
}

/// What a callable does belongs to the tree of the call that invokes it,
/// on whatever worker: its calls carry that root, so their effect records
/// stay while that root is open, and a call that runs again makes the same
/// invocation.
#[test]
fn a_callable_runs_in_the_tree_of_the_call_that_invokes_it() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run({
            let group = group.clone();
            async move {
                for machine in 1..=3 {
                    group.start(machine).await;
                }
                let all = || (1..=3).all(|m| group.worker(m).unwrap().peers().len() == 3);
                group.until("every worker sees every other", all).await;
                let [two, three] = [2, 3].map(|m| group.worker(m).unwrap().id());
                // The callable is worker 3's, the call worker 1's, and the
                // invocation worker 2's.
                let one = group.worker(1).unwrap();
                let lent = one.call(three, "w.lend", vec![], vec![]).await.unwrap();
                let done = one.call(two, "w.through", vec![lent.value], lent.callables);
                let done = done.await;
                assert_eq!(done.unwrap().value, Value::Null);
            }
        });
        let ledger = group.ledger.lock().unwrap();
        let [(_, through), ran @ ..] = &ledger.run_as[..] else {
            panic!("seed {seed}: nothing ran");
        };
        let ran: Vec<Pedigree> = ran.iter().map(|&(_, p)| p).collect();
        assert_eq!(ran.len(), 2, "seed {seed}");
        for p in &ran {
            assert_eq!(p.root, through.root, "seed {seed}");
            assert_eq!(p.request, ran[0].request, "seed {seed}");
            assert_ne!(p.request, through.request, "seed {seed}");
        }
        assert_eq!(ledger.runs["lent"], 1, "seed {seed}");
        assert_eq!(world.rootless(), [""; 0], "seed {seed}");
    }
}
