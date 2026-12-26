#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("window activation failed: {0}")]
    ActivationFailed(#[source] Box<Error>),
    #[error("blocked: {0}")]
    Blocked(String),
    #[error("portal denied: {0}")]
    PortalDenied(String),
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("timeout: {0}")]
    Timeout(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[cfg(feature = "capture")]
impl From<ashpd::Error> for Error {
    fn from(e: ashpd::Error) -> Self {
        match e {
            ashpd::Error::Response(_)
            | ashpd::Error::Portal(
                ashpd::PortalError::NotAllowed(_) | ashpd::PortalError::Cancelled(_),
            ) => Self::PortalDenied(e.to_string()),
            _ => Self::Unavailable(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
