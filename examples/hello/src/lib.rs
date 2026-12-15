//! A minimal NoXerve service.
//!
//! * `echo` returns its arguments unchanged.
//! * `whoami` returns this worker's id and its peers.
//! * `greeter` returns a *callable*: a function of this worker that the
//!   caller can keep, pass to other workers or store in a replicated
//!   variable, and invoke later. Every invocation is routed back here, to
//!   `invoke-callable`.

wit_bindgen::generate!({
    world: "service-worker",
    path: "../../wit",
});

use exports::noxerve::agent::service::Guest;
use noxerve::agent::log::{Level, write as log};
use noxerve::agent::types::{Callable, Error, Payload};
use noxerve::agent::worker;
use noxerve_datatype::{CallableIndex, Value};

const GREETER: u64 = 1;

struct Hello;

fn encode(value: Value, callables: Vec<Callable>) -> Result<Payload, Error> {
    let p = noxerve_datatype::Payload::encode(&value, callables)
        .map_err(|e| Error::Remote(e.to_string()))?;
    Ok(Payload {
        data: p.data,
        callables: p.callables,
    })
}

impl Guest for Hello {
    fn start() -> Result<(), Error> {
        log(
            Level::Info,
            &format!("hello: worker {} started", worker::my_id()),
        );
        Ok(())
    }

    fn stop() {
        log(Level::Info, "hello: stopping");
    }

    fn handle_call(
        _caller: Option<u64>,
        function_name: String,
        args: Payload,
    ) -> Result<Payload, Error> {
        match function_name.as_str() {
            "echo" => Ok(args),
            "whoami" => encode(
                Value::List(vec![
                    Value::Int(worker::my_id() as i64),
                    Value::List(
                        worker::peers()
                            .into_iter()
                            .map(|w| Value::Int(w as i64))
                            .collect(),
                    ),
                ]),
                vec![],
            ),
            "greeter" => encode(
                Value::Callable(CallableIndex(0)),
                vec![Callable::new(GREETER)],
            ),
            other => Err(Error::NotFound(format!("no function `{other}`"))),
        }
    }

    fn invoke_callable(local_id: u64, _args: Payload) -> Result<Payload, Error> {
        match local_id {
            GREETER => encode(
                Value::Text(format!("hello from worker {}", worker::my_id())),
                vec![],
            ),
            _ => Err(Error::NotFound(format!("no callable {local_id}"))),
        }
    }

    fn drop_callable(_local_id: u64) {}
}

export!(Hello);
