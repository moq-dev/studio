/// Why an egress or one of its endpoints could not be set up.
///
/// What goes wrong with a destination once it is added is reported by its
/// [`State`](crate::State) instead.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	/// The egress configuration is invalid.
	#[error("invalid egress configuration: {0}")]
	Config(&'static str),

	/// The address cannot be dialed as given.
	#[error("{0}")]
	Endpoint(&'static str),

	/// The broadcast was not resolved through an origin, so no destination could reach it.
	#[error("the broadcast has no path in its origin")]
	Standalone,

	/// The TLS configuration for `rtmps://` could not be built.
	#[error("tls: {0}")]
	Tls(std::sync::Arc<moq_tokio::tls::Error>),

	/// The WHIP client could not be built.
	#[error("whip: {0}")]
	Whip(#[from] moq_webrtc::Error),
}

/// A [`std::result::Result`] with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
