//! The five Cordis dispatch primitives share one bound callback contract.
use crate::{
    BailResult, BailValue, Context, Dispatch, DispatchError, DispatchMode, Event, EventRouting,
};

impl Context {
    /// Check arguments, select listeners, then retain the selected callbacks.
    /// Invocation never repeats checks or looks up a replacement registration.
    pub fn dispatch<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
        mode: DispatchMode,
    ) -> Result<Dispatch<E>, DispatchError> {
        let _turn = self.inner().microtasks.enter();
        let (selection, args) = self.prepare_dispatch::<E>(routing, args, mode)?;
        Ok(Dispatch::bind(selection, args, mode, self.clone()))
    }

    /// Run synchronous callbacks and async prefixes now; do not wait for tails.
    pub fn emit<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<(), DispatchError> {
        let _turn = self.inner().microtasks.enter();
        self.observe_dispatch::<E, _>(
            self.dispatch::<E>(routing, args, DispatchMode::Emit)?
                .emit(),
        )
    }

    /// Start every callback now and aggregate errors after all have settled.
    pub fn parallel<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> impl std::future::Future<Output = Result<(), DispatchError>> + Send + 'static + use<E>
    {
        let _turn = self.inner().microtasks.enter();
        let call = self
            .dispatch::<E>(routing, args, DispatchMode::Parallel)
            .map(Dispatch::parallel);
        let context = self.clone();
        async move { context.observe_dispatch::<E, _>(call?.await) }
    }

    pub fn serial<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> impl std::future::Future<Output = Result<Option<E::Output>, DispatchError>>
    + Send
    + 'static
    + use<E>
    where
        E::Output: BailValue,
    {
        let _turn = self.inner().microtasks.enter();
        let call = self
            .dispatch::<E>(routing, args, DispatchMode::Serial)
            .map(Dispatch::serial);
        let context = self.clone();
        async move { context.observe_dispatch::<E, _>(call?.await) }
    }

    pub fn bail<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<BailResult<E::Output>, DispatchError>
    where
        E::Output: BailValue,
    {
        let _turn = self.inner().microtasks.enter();
        self.observe_dispatch::<E, _>(
            self.dispatch::<E>(routing, args, DispatchMode::Bail)?
                .bail(),
        )
    }
}
