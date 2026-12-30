//! The view's primitives, which every function of a service reaches through
//! its `self`.

use core::future::Future;

use crate::calls::OfGrade;
use crate::kernel::Manage;
use crate::law::MayChange;
use crate::{Callable, Error, Payload, State};

/// The primitives of a service's view, each with the grade of the function
/// that runs: declared state, callables and the service management
/// contract. Every view that `#[noxerve::service]` generates has them, and
/// the attribute brings the trait into scope where the `impl` is, so a
/// function writes `self.state(name)`.
///
/// They are the trait's, not the view's own methods, so that every name
/// on the view is the service's. A function of the service may have any
/// name, `state`, `invoke` and `manage` among them, and so may a function
/// of an interface written in WIT first, which then keeps its name on the
/// wire. Rust resolves a type's own method before a trait's, so in a
/// service with a function `invoke`, `self.invoke(..)` is the typed call
/// of that function, and the primitive is `View::invoke(self, ..)`. A
/// primitive added later is a method of this trait too, so it never takes
/// a name from a service.
pub trait View: OfGrade {
    /// Opens the state object declared as `[state.<name>]` in the
    /// manifest, with this function's grade. A function that takes
    /// `&self` reads it, and one that takes `&mut self` also writes it.
    /// Fails with `Error::NotFound` when the manifest does not declare it.
    fn state(&self, name: &str) -> Result<State<Self::Grade>, Error> {
        State::<Self::Grade>::__open(name)
    }

    /// Calls `callable` with `args`, wherever it lives. A callable's law
    /// is not known, so only a function that takes `&mut self` calls one.
    fn invoke(
        &self,
        callable: &Callable,
        args: Payload,
    ) -> impl Future<Output = Result<Payload, Error>>
    where
        Self::Grade: MayChange,
    {
        crate::callables::call(callable, args)
    }

    /// The service management contract, for a service in kernel mode,
    /// with this function's grade. A function that takes `&self` reads
    /// the deployment, and one that takes `&mut self` also changes it.
    fn manage(&self) -> Manage<Self::Grade> {
        Manage::<Self::Grade>::__open()
    }
}

// Every view has the primitives, and from this implementation only, since
// a second one would overlap it.
impl<V: OfGrade> View for V {}
