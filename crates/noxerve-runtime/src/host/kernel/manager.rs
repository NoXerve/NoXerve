//! The `manage` import: calls to the deployment's service manager, and its
//! types in the component's terms.

use noxerve_datatype::Value;
use noxerve_pkg::Law;

use super::send;
use crate::host::bindings::platform::manage;
use crate::host::{WitError, WorkerState};
use crate::kernel::{ServiceEntry, Source};
use crate::manage as contract;

impl WorkerState {
    /// Calls the deployment's service manager, by the contract's law.
    async fn manage(&mut self, function: &str, args: Vec<Value>) -> Result<Value, WitError> {
        let law = contract::law(function).unwrap_or(Law::Once);
        self.may_call(function, Some(law)).map_err(WitError::from)?;
        let addrs = match self.kernel()?.source.clone() {
            Source::Manager(addrs) => addrs,
            Source::Directory(directory) => {
                let managers = |entries: &[ServiceEntry]| -> Vec<String> {
                    entries
                        .iter()
                        .filter(|e| {
                            e.exports.iter().any(|i| {
                                noxerve_pkg::component::platform_interface(i) == Some("manage")
                            })
                        })
                        .flat_map(|e| e.addrs.clone())
                        .collect()
                };
                let cached = self.kernel()?.entries.clone();
                let mut addrs = cached.as_deref().map(managers).unwrap_or_default();
                if addrs.is_empty() {
                    // The manager may have been listed since.
                    let entries = directory.services().await.map_err(WitError::from)?;
                    addrs = managers(&entries);
                    self.kernel()?.entries = Some(entries);
                }
                addrs
            }
        };
        if addrs.is_empty() {
            return Err(WitError::Unavailable(format!(
                "the deployment runs no service manager: no service exports {}",
                contract::INTERFACE
            )));
        }
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let mesh = self.mesh.clone();
        let presenting = self.on_behalf(None)?;
        let (pedigree, _root, _) = self.begin(function, &args);
        let (answer, _, _) = send(
            &mesh,
            None,
            &addrs,
            function,
            args,
            &mut None,
            presenting.as_ref(),
            law.may_repeat(),
            deadline,
            &pedigree,
        )
        .await;
        answer.map(|(v, _)| v).map_err(WitError::from)
    }

    /// `manage.status`, read into the contract's types.
    pub(super) async fn read_status(&mut self) -> Result<contract::Deployment, WitError> {
        let value = self.manage(contract::STATUS, Vec::new()).await?;
        contract::Deployment::from_value(&value).map_err(|e| off_contract(contract::STATUS, e))
    }

    async fn generation_of(&mut self, function: &str, args: Vec<Value>) -> Result<u64, WitError> {
        let value = self.manage(function, args).await?;
        contract::generation_from(&value).map_err(|e| off_contract(function, e))
    }
}

fn off_contract(function: &str, e: String) -> WitError {
    WitError::Invalid(format!(
        "the service manager answered {function} with a value outside the contract: {e}"
    ))
}

fn bounds(b: &manage::Bounds) -> contract::Bounds {
    contract::Bounds {
        min: b.min,
        max: b.max,
    }
}

fn wit_bounds(b: contract::Bounds) -> manage::Bounds {
    manage::Bounds {
        min: b.min,
        max: b.max,
    }
}

fn wit_state(s: contract::WorkerState) -> manage::WorkerState {
    match s {
        contract::WorkerState::Starting => manage::WorkerState::Starting,
        contract::WorkerState::Waiting => manage::WorkerState::Waiting,
        contract::WorkerState::Running => manage::WorkerState::Running,
        contract::WorkerState::Restarting => manage::WorkerState::Restarting,
        contract::WorkerState::Stopping => manage::WorkerState::Stopping,
    }
}

fn wit_deployment(d: contract::Deployment) -> manage::Deployment {
    manage::Deployment {
        generation: d.generation,
        services: d
            .services
            .into_iter()
            .map(|s| manage::ServiceStatus {
                id: s.id,
                version: s.version,
                digest: s.digest,
                exports: s.exports,
                kernel: s.kernel,
                bounds: wit_bounds(s.bounds),
                running: s.running,
            })
            .collect(),
        workers: d
            .workers
            .into_iter()
            .map(|w| manage::WorkerStatus {
                service: w.service,
                digest: w.digest,
                node: w.node,
                worker: w.worker,
                state: wit_state(w.state),
                addrs: w.addrs,
                restarts: w.restarts,
            })
            .collect(),
        unreachable: d.unreachable,
    }
}

impl manage::Host for WorkerState {
    async fn status(&mut self) -> wasmtime::Result<Result<manage::Deployment, WitError>> {
        Ok(self.read_status().await.map(wit_deployment))
    }

    async fn start(
        &mut self,
        service_id: String,
        b: manage::Bounds,
    ) -> wasmtime::Result<Result<u64, WitError>> {
        let args = vec![Value::Text(service_id), bounds(&b).to_value()];
        Ok(self.generation_of(contract::START, args).await)
    }

    async fn stop(&mut self, service_id: String) -> wasmtime::Result<Result<u64, WitError>> {
        Ok(self
            .generation_of(contract::STOP, vec![Value::Text(service_id)])
            .await)
    }

    async fn apply(
        &mut self,
        services: Vec<manage::Wanted>,
    ) -> wasmtime::Result<Result<u64, WitError>> {
        let wanted = services
            .iter()
            .map(|w| {
                contract::Wanted {
                    digest: w.digest.clone(),
                    bounds: bounds(&w.bounds),
                }
                .to_value()
            })
            .collect();
        Ok(self
            .generation_of(contract::APPLY, vec![Value::List(wanted)])
            .await)
    }

    async fn rollback(&mut self) -> wasmtime::Result<Result<u64, WitError>> {
        Ok(self.generation_of(contract::ROLLBACK, Vec::new()).await)
    }

    async fn logs(
        &mut self,
        service_id: String,
        cursor: String,
    ) -> wasmtime::Result<Result<manage::Output, WitError>> {
        let args = vec![Value::Text(service_id), Value::Text(cursor)];
        let value = match self.manage(contract::LOGS, args).await {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        Ok(contract::Output::from_value(&value)
            .map(|o| manage::Output {
                parts: o
                    .parts
                    .into_iter()
                    .map(|p| manage::LogPart {
                        service: p.service,
                        node: p.node,
                        worker: p.worker,
                        text: p.text,
                    })
                    .collect(),
                cursor: o.cursor,
            })
            .map_err(|e| off_contract(contract::LOGS, e)))
    }
}
