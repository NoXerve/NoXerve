"""The bugs that plants.py plants in the host, which keeps compiled code
private to its account, one service per process, coarse clocks for its guests, a
worker's memory and resource table counted in total, the node's memory
held to its cap, canonical NaNs and
the list of WebAssembly features (docs/security.md), and invocations that
give up the store while they wait and extend the chain in place, and
refusals that stay definite on the wire. Each entry names the
file, the text there, and the text that plants the bug, and each check
ends well only if a test finds it."""

from plants_paths import FAILS, ISOLATION, PLACEMENT, RUNTIME, on

PLANTS = {
    # A call, or an invocation, stages its callables without taking room
    # among the callers' handles.
    "call-takes-no-room": [
        (
            RUNTIME + "host/calls.rs",
            "StagedRoom::take(&a.get().staging, account, handles.len())",
            "StagedRoom::take(&a.get().staging, account, "
            f"if {on('call-takes-no-room')} {{ 0 }} else {{ handles.len() }})",
        )
    ],
    "invoke-takes-no-room": [
        (
            RUNTIME + "host/calls.rs",
            "StagedRoom::take(&a.get().staging, invoker, handles.len())",
            "StagedRoom::take(&a.get().staging, invoker, "
            f"if {on('invoke-takes-no-room')} {{ 0 }} else {{ handles.len() }})",
        )
    ],
    # Callers' staged handles may fill the whole resource table, with no
    # part kept for the guest's own.
    "no-guest-reserve": [
        (
            ISOLATION,
            "let part = cap - cap / 2;",
            f"let part = if {on('no-guest-reserve')} {{ cap }} else {{ cap - cap / 2 }};",
        )
    ],
    # A call whose arguments do not convert gives back only the callables
    # still offered, not an owned one that an earlier argument took. (A
    # call that fails to start gives back every callable too, but its
    # failure traps the store, so no test sees that path.)
    "forgets-only-unused": [
        (
            RUNTIME + "host/calls.rs",
            "forget_offered(&mut store, all);",
            f"forget_offered(&mut store, if {on('forgets-only-unused')} {{ unused }} else {{ all }});",
        ),
    ],
    # A result's sessions stay in the resource table when its callables
    # cannot be given.
    "keeps-sessions-on-failed-give": [
        (
            RUNTIME + "host/kernel.rs",
            "let _ = self.table.delete(session);",
            f"if !{on('keeps-sessions-on-failed-give')} {{ let _ = self.table.delete(session); }}",
        )
    ],
    "shared-cache-dir": [
        (
            RUNTIME + "host.rs",
            "noxerve_net::create_private_dir(dir)?;",
            f"if {on('shared-cache-dir')} {{ std::fs::create_dir_all(dir)?; }} "
            "else { noxerve_net::create_private_dir(dir)?; }",
        )
    ],
    "two-services-one-host": [
        (
            ISOLATION,
            "if held != service {",
            f"if held != service && !{on('two-services-one-host')} {{",
        )
    ],
    "fine-clock": [
        (
            ISOLATION,
            "let nanos = d.as_nanos() / step * step;",
            f"let nanos = if {on('fine-clock')} {{ d.as_nanos() }} "
            "else { d.as_nanos() / step * step };",
        )
    ],
    # The budget counts each memory alone, as wasmtime's own limits do.
    "budget-one-memory": [
        (
            ISOLATION,
            "Ok(self.take(desired.saturating_sub(current)))",
            f"Ok(if {on('budget-one-memory')} {{ desired <= self.left }} "
            "else { self.take(desired.saturating_sub(current)) })",
        )
    ],
    "nan-not-canonical": [
        (
            ISOLATION,
            "config.cranelift_nan_canonicalization(true);",
            f"config.cranelift_nan_canonicalization(!{on('nan-not-canonical')});",
        )
    ],
    # The engine keeps wasmtime's default features beside the list. (Every
    # feature, WasmFeatures::all(), would only stop the engine from being
    # made, since wasmtime refuses features it does not support.)
    "features-by-default": [
        (
            ISOLATION,
            "config.wasm_features(WasmFeatures::all(), false);",
            f"if !{on('features-by-default')} {{ config.wasm_features(WasmFeatures::all(), false); }}",
        )
    ],
    # Callables pushed before the resource table filled stay in it.
    "keeps-partial-pushes": [
        (
            ISOLATION,
            "let _ = table.delete(r);",
            f"if !{on('keeps-partial-pushes')} {{ let _ = table.delete(r); }}",
        )
    ],
    # Level 2's `call.invoke` holds its worker's store while the callable
    # runs, as a synchronous import would, so a callable that calls back
    # into the invoking worker waits for that worker until its deadline.
    "invoke-holds-the-store": [
        (
            RUNTIME + "host/call.rs",
            "            answer = invocation.run(permit) => answer,\n",
            f"            answer = async {{ if {on('invoke-holds-the-store')} {{ "
            "let invoked = invocation.run(permit); "
            "accessor.with(|_s| tokio::task::block_in_place(|| "
            "tokio::runtime::Handle::current().block_on(invoked))) "
            "} else { invocation.run(permit).await } } => answer,\n",
        )
    ],
    # An invocation starts a chain in place of its own, so a chain through
    # callables escapes the bounds of a chain of calls.
    "invoke-resets-the-path": [
        (
            RUNTIME + "mesh/invoke.rs",
            "let path = crate::host::in_place_path();",
            f"let path = if {on('invoke-resets-the-path')} {{ Vec::new() }} "
            "else { crate::host::in_place_path() };",
        )
    ],
    # The invoker sends an invocation from a call that reads without
    # checking the law its callable's id carries, so the refusal comes
    # from the owner, over the wire, as `invalid`.
    "invoker-skips-the-law": [
        (
            RUNTIME + "mesh/invoke.rs",
            "law_refusal(reads, name.local_id)",
            f"law_refusal(reads && !{on('invoker-skips-the-law')}, name.local_id)",
        )
    ],
    # A refusal goes out as `unavailable`, an unknown outcome, as it did
    # before the wire had a kind for it.
    "refusal-as-unavailable": [
        (
            RUNTIME + "wire/failure.rs",
            "            kind: FailureKind::Refused,\n            message: why.to_string(),",
            f"            kind: if {on('refusal-as-unavailable')} {{ FailureKind::Unavailable }} "
            "else { FailureKind::Refused },\n            message: why.to_string(),",
        )
    ],
    # A call whose last attempt was refused fails with the refusal, though
    # an attempt before it may have run.
    "refusal-hides-an-unknown-outcome": [
        (
            PLACEMENT + "tries.rs",
            "(Err(_), Some(unknown)) if said.ran_nothing() => Err(unknown.clone()),",
            "(Err(_), Some(unknown)) if said.ran_nothing() "
            f"&& !{on('refusal-hides-an-unknown-outcome')} => Err(unknown.clone()),",
        )
    ],
    # A routed call whose last attempt was refused fails with the refusal,
    # as its driver drops what the attempts before it said.
    "routed-refusal-hides-an-unknown-outcome": [
        (
            RUNTIME + "mesh/routing.rs",
            "                    return tried.answer(answer.expect(\"an attempt ended\"));\n"
            "                }\n                Some(calls::Output::Fail(_, f))",
            "                    let answer = answer.expect(\"an attempt ended\");\n"
            f"                    return if {on('routed-refusal-hides-an-unknown-outcome')} "
            "{ answer } else { tried.answer(answer) };\n"
            "                }\n                Some(calls::Output::Fail(_, f))",
        )
    ],
    # A refusal that a run passed up stays `refused`, though the run may
    # have changed something before it.
    "passed-up-refusal-definite": [
        (
            RUNTIME + "wire/failure.rs",
            "Said::Unknown if !self.is_unknown() => Failure::new(",
            "Said::Unknown if !self.is_unknown() "
            f"&& !{on('passed-up-refusal-definite')} => Failure::new(",
        )
    ],
    # A refused attempt counts as a try, so a call that may not repeat
    # stops at the first worker that refuses it, though nothing ran.
    "refusal-uses-a-try": [
        (
            PLACEMENT + "tries.rs",
            "if matches!(said, Said::Unsent | Said::Refused) {",
            "if said == Said::Unsent || said == Said::Refused "
            f"&& !{on('refusal-uses-a-try')} {{",
        )
    ],
    # A start reads the node's leases but leaves what they hold out of the
    # cap's sum, so nothing holds the node's workers to the cap together.
    "node-cap-skipped": [
        (
            RUNTIME + "host/node.rs",
            "            total: leases.total,\n",
            f"            total: if {on('node-cap-skipped')} {{ 0 }} else {{ leases.total }},\n",
        )
    ],
    "resource-table-unbounded": [
        (
            RUNTIME + "host/renew.rs",
            "table: super::isolation::resource_table(manifest.limits.memory_mb),",
            f"table: if {on('resource-table-unbounded')} {{ wasmtime::component::ResourceTable::new() }} "
            "else { super::isolation::resource_table(manifest.limits.memory_mb) },",
        )
    ],
}

# By name, the test that finds each bug.
CHECKS = {
    "call-takes-no-room": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::calls_and_invocations_take_their_callers_room -- --exact",
    "invoke-takes-no-room": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::calls_and_invocations_take_their_callers_room -- --exact",
    "no-guest-reserve": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::one_caller_cannot_fill_a_workers_resource_table -- --exact",
    "forgets-only-unused": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::bad_calls_with_an_owned_callable_leave_no_handle_behind -- --exact",
    "keeps-sessions-on-failed-give": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_result_is_given_with_its_sessions_all_or_none -- --exact",
    "shared-cache-dir": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::the_compiled_code_is_this_accounts_alone -- --exact",
    "two-services-one-host": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_host_runs_workers_of_one_service_only -- --exact",
    "fine-clock": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_guest_reads_time_in_steps -- --exact",
    "budget-one-memory": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_worker_cannot_exceed_its_memory_across_memories -- --exact",
    "nan-not-canonical": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_float_operation_gives_the_canonical_nan -- --exact",
    "features-by-default": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::a_component_using_a_feature_outside_its_level_is_refused -- --exact",
    "keeps-partial-pushes": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::callables_past_the_resource_cap_are_given_all_or_none -- --exact",
    # Its test needs the calls guest, which calls-guest.sh builds first.
    "invoke-holds-the-store": "crates/noxerve-check/calls-guest.sh " + FAILS
    + "-p noxerve-runtime --lib host::tests::calls::laws::"
    "a_callable_that_calls_back_into_its_invoker_runs_while_its_invoker_waits "
    "-- --ignored --exact",
    "invoke-resets-the-path": "crates/noxerve-check/calls-guest.sh " + FAILS
    + "-p noxerve-runtime --lib host::tests::calls::laws::"
    "a_chain_through_invocations_deeper_than_its_bound_is_refused "
    "-- --ignored --exact",
    "invoker-skips-the-law": FAILS + "-p noxerve-runtime --lib "
    "worker::callable::tests::a_reading_invoker_refuses_another_workers_callable_itself "
    "-- --exact",
    "node-cap-skipped": FAILS + "-p noxerve-runtime --lib "
    "host::node::tests::a_start_past_the_nodes_cap_is_refused -- --exact",
    "resource-table-unbounded": FAILS + "-p noxerve-runtime --lib "
    "host::isolation::tests::callables_past_the_resource_cap_are_given_all_or_none -- --exact",
    "refusal-as-unavailable": FAILS + "-p noxerve-runtime --lib "
    "host::tests::refusals::every_local_refusal_is_refused -- --exact",
    "passed-up-refusal-definite": FAILS + "-p noxerve-runtime --lib "
    "host::tests::refusals::a_refusal_that_a_run_passes_up_is_unknown -- --exact",
    "refusal-uses-a-try": FAILS + "-p noxerve-runtime --lib "
    "machines::calls::tests::refusals::a_refused_attempt_counts_as_none_and_its_worker_is_not_tried_again "
    "-- --exact",
    "refusal-hides-an-unknown-outcome": FAILS + "-p noxerve-placement --lib "
    "tries::tests::after_an_unknown_attempt_no_failure_that_ran_nothing_is_the_calls "
    "-- --exact",
    # Its test needs the calls guest, which calls-guest.sh builds first.
    "routed-refusal-hides-an-unknown-outcome": "crates/noxerve-check/calls-guest.sh " + FAILS
    + "-p noxerve-runtime --lib host::tests::calls::admission::"
    "a_routed_call_refused_after_an_unknown_attempt_is_unknown "
    "-- --ignored --exact",
}
