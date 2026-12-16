//! The service management interface, `noxerve:platform/manage`: the
//! contract between the deployment's service manager, which implements it,
//! and kernel-mode services that call it, such as shells and AI tools
//! (protocol.md, section 9.10).
//!
//! NoXerve defines the contract and implements no service manager. A
//! service manager's workers answer calls named `manage.<function>`, such
//! as [`STATUS`], with the arguments and results below as NoxDataType
//! values, converted from the WIT types as for any call: a record is a map
//! by field name, an `option` is null or the value, an `enum` is its case
//! as text. A function's `error` is the call's [`Failure`](crate::Failure),
//! whose kind is the error's case.
//!
//! | Function | Arguments | Result | Law |
//! |---|---|---|---|
//! | [`STATUS`] | none | [`Deployment`] | `read-only` |
//! | [`START`] | a service id, [`Bounds`] | the generation | `idempotent` |
//! | [`STOP`] | a service id | the generation | `idempotent` |
//! | [`APPLY`] | a list of [`Wanted`] | the generation | `idempotent` |
//! | [`ROLLBACK`] | none | the generation | `once` |
//! | [`LOGS`] | a service id, a cursor | [`Output`] | `read-only` |
//!
//! The laws are part of the contract: a manager registers each function
//! with the law above (for a program's own functions, with
//! [`Functions::add_with`](crate::worker::Functions::add_with)). `start`,
//! `stop` and `apply` are idempotent because a change that leaves the
//! deployment as it is writes no new generation: the manager answers it
//! with the current one.

use std::collections::BTreeMap;

use noxerve_datatype::Value;
use noxerve_pkg::Law;
use noxerve_placement::WorkerId;

/// The interface's name.
pub const INTERFACE: &str = "noxerve:platform/manage@0.1.0";
/// `status`: the deployment, its services and their workers.
pub const STATUS: &str = "manage.status";
/// `start(service-id, bounds)`: runs a service within bounds.
pub const START: &str = "manage.start";
/// `stop(service-id)`: stops a service everywhere.
pub const STOP: &str = "manage.stop";
/// `apply(services)`: makes these the deployment's services.
pub const APPLY: &str = "manage.apply";
/// `rollback()`: returns to the previous generation's services.
pub const ROLLBACK: &str = "manage.rollback";
/// `logs(service-id, cursor)`: output of a service's workers.
pub const LOGS: &str = "manage.logs";

/// Every function of the contract, with its law.
pub const FUNCTIONS: [(&str, Law); 6] = [
    (STATUS, Law::ReadOnly),
    (START, Law::Idempotent),
    (STOP, Law::Idempotent),
    (APPLY, Law::Idempotent),
    (ROLLBACK, Law::Once),
    (LOGS, Law::ReadOnly),
];

/// The law the contract gives `function` (`manage.status`, ...).
pub fn law(function: &str) -> Option<Law> {
    FUNCTIONS
        .iter()
        .find(|(name, _)| *name == function)
        .map(|(_, law)| *law)
}

/// Bounds on the number of a service's workers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    /// At least this many.
    pub min: Option<u32>,
    /// At most this many.
    pub max: Option<u32>,
}

/// A service of the deployment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    /// Its id.
    pub id: String,
    /// Its version.
    pub version: String,
    /// The BLAKE3 digest of its package, hex.
    pub digest: String,
    /// The interfaces it exports.
    pub exports: Vec<String>,
    /// Whether it runs in kernel mode.
    pub kernel: bool,
    /// The bounds on its workers, from its manifest and the deployment.
    pub bounds: Bounds,
    /// How many of its workers serve now.
    pub running: u32,
}

/// What a worker is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerState {
    /// Its process is starting.
    #[default]
    Starting,
    /// It waits for another worker of its service to join through.
    Waiting,
    /// It serves.
    Running,
    /// It stopped unexpectedly and starts again.
    Restarting,
    /// It is leaving.
    Stopping,
}

impl WorkerState {
    /// Every state.
    pub const ALL: [WorkerState; 5] = [
        WorkerState::Starting,
        WorkerState::Waiting,
        WorkerState::Running,
        WorkerState::Restarting,
        WorkerState::Stopping,
    ];

    /// The state's name in the WIT.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerState::Starting => "starting",
            WorkerState::Waiting => "waiting",
            WorkerState::Running => "running",
            WorkerState::Restarting => "restarting",
            WorkerState::Stopping => "stopping",
        }
    }
}

/// One worker of a service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerStatus {
    /// Its service.
    pub service: String,
    /// The digest of the package it runs.
    pub digest: String,
    /// The node it runs on, as the node's host names it.
    pub node: String,
    /// Its worker id, once it serves.
    pub worker: Option<WorkerId>,
    /// What it is doing.
    pub state: WorkerState,
    /// Where it listens, its member address first.
    pub addrs: Vec<String>,
    /// How often it was started again.
    pub restarts: u32,
}

/// The deployment and its workers: what [`STATUS`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deployment {
    /// The deployment's generation.
    pub generation: u64,
    /// Its services.
    pub services: Vec<ServiceStatus>,
    /// Their workers, on every node the manager reached.
    pub workers: Vec<WorkerStatus>,
    /// The nodes the manager could not reach, by name.
    pub unreachable: Vec<String>,
}

impl Deployment {
    /// The member addresses of the running workers of `service`.
    pub fn addrs_of(&self, service: &str) -> Vec<String> {
        self.workers
            .iter()
            .filter(|w| w.service == service && w.state == WorkerState::Running)
            .filter_map(|w| w.addrs.first().cloned())
            .collect()
    }
}

/// A service the deployment should run: an argument of [`APPLY`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    /// The digest of an installed package, hex.
    pub digest: String,
    /// Bounds that narrow the manifest's own.
    pub bounds: Bounds,
}

/// New output of one worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogPart {
    /// Its service.
    pub service: String,
    /// The node it runs on.
    pub node: String,
    /// Its worker id, if it has one.
    pub worker: Option<WorkerId>,
    /// The text.
    pub text: String,
}

/// Output of a service's workers, and where to continue: what [`LOGS`]
/// returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// New output, per worker.
    pub parts: Vec<LogPart>,
    /// Where the next read starts. Opaque to the caller.
    pub cursor: String,
}

// ----- values ----------------------------------------------------------------

type Fields = BTreeMap<String, Value>;

fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::Map(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

fn texts(items: &[String]) -> Value {
    Value::List(items.iter().map(|s| text(s)).collect())
}

fn int(n: impl Into<i64>) -> Value {
    Value::Int(n.into())
}

fn option(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

fn worker_value(w: Option<WorkerId>) -> Value {
    // A worker id has its top bit cleared, so it fits an `Int`.
    option(w.map(|w| Value::Int(w as i64)))
}

fn fields<'a>(v: &'a Value, what: &str) -> Result<&'a Fields, String> {
    match v {
        Value::Map(m) => Ok(m),
        other => Err(format!("{what}: expected a record, got {other:?}")),
    }
}

fn get<'a>(m: &'a Fields, key: &str) -> Result<&'a Value, String> {
    m.get(key)
        .ok_or_else(|| format!("field `{key}` is missing"))
}

fn get_text(m: &Fields, key: &str) -> Result<String, String> {
    match get(m, key)? {
        Value::Text(s) => Ok(s.clone()),
        other => Err(format!("`{key}`: expected text, got {other:?}")),
    }
}

fn get_texts(m: &Fields, key: &str) -> Result<Vec<String>, String> {
    list(get(m, key)?, key)?
        .iter()
        .map(|v| match v {
            Value::Text(s) => Ok(s.clone()),
            other => Err(format!("`{key}`: expected text, got {other:?}")),
        })
        .collect()
}

fn get_bool(m: &Fields, key: &str) -> Result<bool, String> {
    match get(m, key)? {
        Value::Bool(b) => Ok(*b),
        other => Err(format!("`{key}`: expected a boolean, got {other:?}")),
    }
}

fn number<T: TryFrom<i64>>(v: &Value, key: &str) -> Result<T, String> {
    match v {
        Value::Int(i) => T::try_from(*i).map_err(|_| format!("`{key}`: {i} is out of range")),
        other => Err(format!("`{key}`: expected an integer, got {other:?}")),
    }
}

fn get_number<T: TryFrom<i64>>(m: &Fields, key: &str) -> Result<T, String> {
    number(get(m, key)?, key)
}

/// A missing `option` field is `none`, as for any record argument.
fn get_option<T>(
    m: &Fields,
    key: &str,
    f: impl FnOnce(&Value) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => f(v).map(Some),
    }
}

fn list<'a>(v: &'a Value, what: &str) -> Result<&'a [Value], String> {
    match v {
        Value::List(items) => Ok(items),
        other => Err(format!("`{what}`: expected a list, got {other:?}")),
    }
}

impl Bounds {
    /// The value of a `bounds` record.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("min", option(self.min.map(int))),
            ("max", option(self.max.map(int))),
        ])
    }

    /// Reads a `bounds` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "bounds")?;
        Ok(Bounds {
            min: get_option(m, "min", |v| number(v, "min"))?,
            max: get_option(m, "max", |v| number(v, "max"))?,
        })
    }
}

impl ServiceStatus {
    /// The value of a `service-status` record.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("id", text(&self.id)),
            ("version", text(&self.version)),
            ("digest", text(&self.digest)),
            ("exports", texts(&self.exports)),
            ("kernel", Value::Bool(self.kernel)),
            ("bounds", self.bounds.to_value()),
            ("running", int(self.running)),
        ])
    }

    /// Reads a `service-status` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "service-status")?;
        Ok(ServiceStatus {
            id: get_text(m, "id")?,
            version: get_text(m, "version")?,
            digest: get_text(m, "digest")?,
            exports: get_texts(m, "exports")?,
            kernel: get_bool(m, "kernel")?,
            bounds: Bounds::from_value(get(m, "bounds")?)?,
            running: get_number(m, "running")?,
        })
    }
}

impl WorkerStatus {
    /// The value of a `worker-status` record.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("service", text(&self.service)),
            ("digest", text(&self.digest)),
            ("node", text(&self.node)),
            ("worker", worker_value(self.worker)),
            ("state", text(self.state.as_str())),
            ("addrs", texts(&self.addrs)),
            ("restarts", int(self.restarts)),
        ])
    }

    /// Reads a `worker-status` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "worker-status")?;
        let state = get_text(m, "state")?;
        Ok(WorkerStatus {
            service: get_text(m, "service")?,
            digest: get_text(m, "digest")?,
            node: get_text(m, "node")?,
            worker: get_option(m, "worker", |v| number(v, "worker"))?,
            state: WorkerState::ALL
                .into_iter()
                .find(|s| s.as_str() == state)
                .ok_or_else(|| format!("`state`: no case `{state}`"))?,
            addrs: get_texts(m, "addrs")?,
            restarts: get_number(m, "restarts")?,
        })
    }
}

impl Deployment {
    /// The value of a `deployment` record, as [`STATUS`] returns it.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("generation", generation(self.generation)),
            (
                "services",
                Value::List(self.services.iter().map(ServiceStatus::to_value).collect()),
            ),
            (
                "workers",
                Value::List(self.workers.iter().map(WorkerStatus::to_value).collect()),
            ),
            ("unreachable", texts(&self.unreachable)),
        ])
    }

    /// Reads a `deployment` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "deployment")?;
        Ok(Deployment {
            generation: get_number(m, "generation")?,
            services: list(get(m, "services")?, "services")?
                .iter()
                .map(ServiceStatus::from_value)
                .collect::<Result<_, _>>()?,
            workers: list(get(m, "workers")?, "workers")?
                .iter()
                .map(WorkerStatus::from_value)
                .collect::<Result<_, _>>()?,
            unreachable: get_texts(m, "unreachable")?,
        })
    }
}

impl Wanted {
    /// The value of a `wanted` record.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("digest", text(&self.digest)),
            ("bounds", self.bounds.to_value()),
        ])
    }

    /// Reads a `wanted` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "wanted")?;
        Ok(Wanted {
            digest: get_text(m, "digest")?,
            bounds: Bounds::from_value(get(m, "bounds")?)?,
        })
    }
}

impl LogPart {
    /// The value of a `log-part` record.
    pub fn to_value(&self) -> Value {
        record(vec![
            ("service", text(&self.service)),
            ("node", text(&self.node)),
            ("worker", worker_value(self.worker)),
            ("text", text(&self.text)),
        ])
    }

    /// Reads a `log-part` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "log-part")?;
        Ok(LogPart {
            service: get_text(m, "service")?,
            node: get_text(m, "node")?,
            worker: get_option(m, "worker", |v| number(v, "worker"))?,
            text: get_text(m, "text")?,
        })
    }
}

impl Output {
    /// The value of an `output` record, as [`LOGS`] returns it.
    pub fn to_value(&self) -> Value {
        record(vec![
            (
                "parts",
                Value::List(self.parts.iter().map(LogPart::to_value).collect()),
            ),
            ("cursor", text(&self.cursor)),
        ])
    }

    /// Reads an `output` record.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let m = fields(v, "output")?;
        Ok(Output {
            parts: list(get(m, "parts")?, "parts")?
                .iter()
                .map(LogPart::from_value)
                .collect::<Result<_, _>>()?,
            cursor: get_text(m, "cursor")?,
        })
    }
}

/// A generation as a value: the result of [`START`], [`STOP`], [`APPLY`]
/// and [`ROLLBACK`]. Generations stay below 2^63, so they fit an `Int`.
pub fn generation(generation: u64) -> Value {
    Value::Int(i64::try_from(generation).unwrap_or(i64::MAX))
}

/// Reads a generation.
pub fn generation_from(v: &Value) -> Result<u64, String> {
    number(v, "generation")
}

/// Reads [`APPLY`]'s argument, a list of `wanted` records.
pub fn wanted_from(v: &Value) -> Result<Vec<Wanted>, String> {
    list(v, "services")?
        .iter()
        .map(Wanted::from_value)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Deployment {
        Deployment {
            generation: 7,
            services: vec![ServiceStatus {
                id: "org.example.hello".into(),
                version: "0.1.0".into(),
                digest: "ab".into(),
                exports: vec!["example:hello/greet@0.1.0".into()],
                kernel: false,
                bounds: Bounds {
                    min: Some(1),
                    max: None,
                },
                running: 2,
            }],
            workers: vec![WorkerStatus {
                service: "org.example.hello".into(),
                digest: "ab".into(),
                node: "node-a".into(),
                worker: Some(42),
                state: WorkerState::Running,
                addrs: vec!["quic://127.0.0.1:1".into()],
                restarts: 1,
            }],
            unreachable: vec!["node-b".into()],
        }
    }

    #[test]
    fn values_round_trip() {
        let d = sample();
        assert_eq!(Deployment::from_value(&d.to_value()).unwrap(), d);
        let o = Output {
            parts: vec![LogPart {
                service: "s".into(),
                node: "n".into(),
                worker: None,
                text: "hello\n".into(),
            }],
            cursor: "c1".into(),
        };
        assert_eq!(Output::from_value(&o.to_value()).unwrap(), o);
        let w = Wanted {
            digest: "ab".into(),
            bounds: Bounds::default(),
        };
        assert_eq!(
            wanted_from(&Value::List(vec![w.to_value()])).unwrap(),
            vec![w]
        );
        assert_eq!(generation_from(&generation(9)).unwrap(), 9);
        for s in WorkerState::ALL {
            let mut status = sample().workers.remove(0);
            status.state = s;
            assert_eq!(
                WorkerStatus::from_value(&status.to_value()).unwrap(),
                status
            );
        }
    }

    #[test]
    fn values_follow_the_wit_conversion() {
        // Records are maps by field name; a missing option field is none.
        let b = Value::Map(BTreeMap::from([("min".into(), Value::Int(2))]));
        assert_eq!(
            Bounds::from_value(&b).unwrap(),
            Bounds {
                min: Some(2),
                max: None
            }
        );
        let v = sample().to_value();
        let Value::Map(m) = &v else { panic!() };
        assert_eq!(m["generation"], Value::Int(7));
        let Value::List(workers) = &m["workers"] else {
            panic!()
        };
        let Value::Map(w) = &workers[0] else { panic!() };
        assert_eq!(w["state"], Value::Text("running".into()));
        assert_eq!(w["worker"], Value::Int(42));
        assert!(Deployment::from_value(&Value::Null).is_err());
        assert!(
            Bounds::from_value(&Value::Map(BTreeMap::from([(
                "min".into(),
                Value::Int(-1)
            )])))
            .is_err()
        );
    }

    #[test]
    fn the_contract_fixes_the_laws() {
        assert_eq!(law(STATUS), Some(Law::ReadOnly));
        assert_eq!(law(LOGS), Some(Law::ReadOnly));
        for f in [START, STOP, APPLY] {
            assert_eq!(law(f), Some(Law::Idempotent));
        }
        assert_eq!(law(ROLLBACK), Some(Law::Once));
        assert_eq!(law("manage.install"), None);
        let addrs = sample().addrs_of("org.example.hello");
        assert_eq!(addrs, vec!["quic://127.0.0.1:1".to_string()]);
    }
}
