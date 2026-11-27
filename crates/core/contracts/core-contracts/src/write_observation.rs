#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteTransactionOutcome {
    Ok,
    Contention,
    Error,
}
