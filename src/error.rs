/// Errors returned by `skypath-core` desktop operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to activate an existing application window.
    #[error("window activation failed: {0}")]
    ActivationFailed(#[source] Box<Error>),
    /// Operation was denied by session policy or a disabled feature.
    #[error("blocked: {0}")]
    Blocked(String),
    /// User cancelled or denied an XDG Desktop Portal authorization prompt.
    #[error("portal denied: {0}")]
    PortalDenied(String),
    /// Required desktop service, stream, or backend is currently unavailable.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// Caller supplied an out-of-range or malformed argument.
    #[error("invalid argument: {0}")]
    Invalid(String),
    /// Operation exceeded its internal deadline.
    #[error("timeout: {0}")]
    Timeout(&'static str),
    /// Underlying operating system I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    #[cfg(feature = "capture")]
    pub(crate) fn from_ashpd(e: ashpd::Error) -> Self {
        match e {
            ashpd::Error::Response(_)
            | ashpd::Error::Portal(
                ashpd::PortalError::NotAllowed(_) | ashpd::PortalError::Cancelled(_),
            ) => Self::PortalDenied(e.to_string()),
            _ => Self::Unavailable(e.to_string()),
        }
    }
}

/// Convenience result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_messages() {
        assert_eq!(Error::Invalid("bad".into()).to_string(), "invalid argument: bad");
        assert_eq!(Error::Timeout("portal").to_string(), "timeout: portal");
        assert_eq!(
            Error::ActivationFailed(Box::new(Error::Timeout("activate"))).to_string(),
            "window activation failed: timeout: activate"
        );
    }

    #[cfg(feature = "capture")]
    #[test]
    fn from_ashpd_classifies_denials_and_unavailability() {
        let denied = Error::from_ashpd(ashpd::Error::Response(
            ashpd::desktop::ResponseError::Cancelled,
        ));
        assert!(matches!(denied, Error::PortalDenied(_)));

        let not_allowed = Error::from_ashpd(ashpd::Error::Portal(
            ashpd::PortalError::NotAllowed("denied".into()),
        ));
        assert!(matches!(not_allowed, Error::PortalDenied(_)));

        let unavail = Error::from_ashpd(ashpd::Error::Portal(
            ashpd::PortalError::Failed("boom".into()),
        ));
        assert!(matches!(unavail, Error::Unavailable(_)));
    }
}
