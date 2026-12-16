//! Kernel mode: the grant a host program gives a hosted component, and the
//! directory of services that the kernel interfaces reach.
//!
//! A hosted service runs in user mode unless two things hold: its manifest
//! declares `[service] mode = "kernel"`, which asks for it, and its host
//! program grants it, by handing the component's [`Wasm`](crate::worker::Wasm)
//! a [`Kernel`] ([`Wasm::kernel`](crate::worker::Wasm::kernel)). Only then
//! does the runtime library link the kernel world,
//! `noxerve:platform/kernel-worker`, into the component: `dynamic`, to
//! describe and call any service of the deployment by name, and `manage`,
//! to manage its services through the deployment's service manager. The
//! package asks; it never grants. A component that imports a kernel
//! interface without both does not start.
//!
//! The grant says how the kernel interfaces find the deployment's services:
//!
//! * [`Kernel::managed_by`]: from the deployment's service manager, whose
//!   `manage.status` lists the services and the addresses of their workers;
//! * [`Kernel::new`] with a [`Directory`]: from the host program itself,
//!   for example a [`Services`] list it keeps up to date. The service that
//!   exports `noxerve:platform/manage` then answers `manage`.
//!
//! Either way the runtime library decides which worker runs each call.
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use noxerve_runtime::host::Host;
//! # use noxerve_runtime::kernel::Kernel;
//! # use noxerve_runtime::packages::PackageStore;
//! # use noxerve_runtime::worker::{Wasm, Worker};
//! # use noxerve_runtime::{Decision, Presented};
//! # async fn run(
//! #     store: PackageStore,
//! #     host: Arc<Host>,
//! #     admit: impl Fn(&Presented<'_>) -> Decision + Send + Sync + 'static,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let installed = store.find("org.noxerve.shell")?;
//! // Root granted the shell kernel mode in the deployment; this host
//! // program read that grant, and passes it on.
//! let wasm = Wasm::installed(host, &installed, "workers/shell")?
//!     .kernel(Kernel::managed_by(vec!["quic://10.0.0.5:7400".into()]));
//! let worker = Worker::builder("org.noxerve.shell")
//!     .admit(admit)
//!     .wasm(wasm)
//!     .start()
//!     .await?;
//! # Ok(()) }
//! ```

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::packages::Installed;
use crate::wire::Failure;

/// One service of the deployment, as a [`Directory`] lists it.
#[derive(Clone, Debug, Default)]
pub struct ServiceEntry {
    /// Its id, `[service].id` of its manifest.
    pub id: String,
    /// Its version.
    pub version: String,
    /// The BLAKE3 digest of its package, hex.
    pub digest: String,
    /// The interfaces it exports. The deployment's service manager exports
    /// [`manage::INTERFACE`](crate::manage::INTERFACE).
    pub exports: Vec<String>,
    /// Whether its host runs it in kernel mode.
    pub kernel: bool,
    /// The member addresses of some of its workers. Any one will do: the
    /// worker a call reaches chooses which worker of its group runs it.
    pub addrs: Vec<String>,
    /// Its installed package, if the host has it. `dynamic.describe` reads
    /// the service's description from it rather than asking a worker.
    pub package: Option<Installed>,
}

/// Where the kernel interfaces find the deployment's services, given by
/// the host program.
#[async_trait]
pub trait Directory: Send + Sync + 'static {
    /// The deployment's services, with where their workers listen.
    async fn services(&self) -> Result<Vec<ServiceEntry>, Failure>;
}

/// A [`Directory`] that the host program keeps: the services it knows of,
/// replaced whenever it learns of a change.
#[derive(Clone, Debug, Default)]
pub struct Services {
    entries: Arc<Mutex<Vec<ServiceEntry>>>,
}

impl Services {
    /// A directory of `entries`.
    pub fn new(entries: Vec<ServiceEntry>) -> Self {
        Services {
            entries: Arc::new(Mutex::new(entries)),
        }
    }

    /// Replaces the services. Clones of this directory see the change.
    pub fn set(&self, entries: Vec<ServiceEntry>) {
        *self.entries.lock().expect("services lock") = entries;
    }
}

#[async_trait]
impl Directory for Services {
    async fn services(&self) -> Result<Vec<ServiceEntry>, Failure> {
        Ok(self.entries.lock().expect("services lock").clone())
    }
}

/// Where the deployment's services come from.
#[derive(Clone)]
pub(crate) enum Source {
    /// The host program's directory.
    Directory(Arc<dyn Directory>),
    /// The service manager at these addresses.
    Manager(Vec<String>),
}

/// The grant of kernel mode to one hosted component, from its host program.
#[derive(Clone)]
pub struct Kernel {
    pub(crate) source: Source,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.source {
            Source::Directory(_) => f.write_str("Kernel(directory)"),
            Source::Manager(addrs) => write!(f, "Kernel(managed by {addrs:?})"),
        }
    }
}

impl Kernel {
    /// Grants kernel mode, with the deployment's services listed by
    /// `directory`. `manage` calls go to the service it lists as exporting
    /// [`manage::INTERFACE`](crate::manage::INTERFACE).
    pub fn new(directory: impl Directory) -> Self {
        Kernel {
            source: Source::Directory(Arc::new(directory)),
        }
    }

    /// Grants kernel mode, with the deployment's services listed by its
    /// service manager, whose workers listen at `addrs`: `manage` calls go
    /// there, and the services and their workers come from `manage.status`.
    pub fn managed_by(addrs: Vec<String>) -> Self {
        Kernel {
            source: Source::Manager(addrs),
        }
    }
}
