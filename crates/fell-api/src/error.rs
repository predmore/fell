use std::fmt;

/// Stable classifications for failures crossing the service boundary.
///
/// Classify structured host errors at the adapter. Discard dependency
/// messages and debug output, including mail text, server replies, paths
/// and credentials. Unknown failures map to `Internal`.
///
/// Define operation-specific outcomes the client must distinguish as typed
/// method results. Examples include invalid search syntax and undo that
/// requires confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
#[non_exhaustive]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ErrorCode {
    InvalidArgument = 1,
    NotFound = 2,
    Conflict = 3,
    PermissionDenied = 4,
    Unavailable = 5,
    Internal = 6,
    Unsupported = 7,
}

/// A service failure containing only a safe classification and retry advice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ApiError {
    pub code: ErrorCode,
    /// Set when this operation can safely be retried after a transient failure.
    pub retryable: bool,
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self.code {
            ErrorCode::InvalidArgument => "Invalid request",
            ErrorCode::NotFound => "Item not found",
            ErrorCode::Conflict => "Mailbox state changed",
            ErrorCode::PermissionDenied => "Permission denied",
            ErrorCode::Unavailable => "Mailbox unavailable",
            ErrorCode::Internal => "Mailbox operation failed",
            ErrorCode::Unsupported => "Operation unavailable",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ApiError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_has_fixed_display_and_no_raw_error_source() {
        let error = ApiError {
            code: ErrorCode::Internal,
            retryable: false,
        };
        assert_eq!(error.to_string(), "Mailbox operation failed");
        assert!(std::error::Error::source(&error).is_none());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn error_serializes_only_its_code_and_retry_advice() {
        let error = ApiError {
            code: ErrorCode::Unavailable,
            retryable: true,
        };
        let encoded = serde_json::to_value(error).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"code": "unavailable", "retryable": true}),
        );
        assert_eq!(serde_json::from_value::<ApiError>(encoded).unwrap(), error);
    }
}
