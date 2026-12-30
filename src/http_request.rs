//! HTTP requests for the Anthropic API, independent of the HTTP client.
//!
//! Enable `reqwest` to convert an [`HttpRequest`] to an asynchronous request
//! or request builder. The `reqwest-blocking` feature also enables blocking
//! requests. Both request types implement [`TryFrom<HttpRequest>`].

use std::{fmt, sync::Arc};

/// An HTTPS request ready to pass to an HTTP client.
///
/// [`fmt::Debug`] and [`fmt::Display`] redact API keys, authorization headers
/// and cookies, but include the request body. The [`Self::headers`] field and
/// [`Self::render_headers`] expose the original values.
pub struct HttpRequest {
    /// Request host without the scheme or path.
    pub host: String,
    /// Request path, including the leading slash.
    pub path: String,
    /// HTTP method.
    pub method: &'static str,
    /// Request headers, including credentials.
    pub headers: Vec<(&'static str, Arc<str>)>,
    /// Request body.
    pub body: String,
}

/// Identifies credential headers regardless of their capitalization.
fn is_sensitive_header(name: &str) -> bool {
    [
        "x-api-key",
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
    ]
    .iter()
    .any(|sensitive| name.eq_ignore_ascii_case(sensitive))
}

impl HttpRequest {
    /// Renders the raw headers separated by newlines, without adding `Host`.
    ///
    /// The result includes credentials such as `x-api-key`. Do not log it.
    pub fn render_headers(&self) -> String {
        self.headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Yields headers for display without exposing credentials.
    fn redacted_headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(name, value)| {
            let value = if is_sensitive_header(name) {
                "[REDACTED]"
            } else {
                value.as_ref()
            };
            (*name, value)
        })
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("host", &self.host)
            .field("path", &self.path)
            .field("method", &self.method)
            .field("headers", &self.redacted_headers().collect::<Vec<_>>())
            .field("body", &self.body)
            .finish()
    }
}

impl fmt::Display for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} {} HTTP/1.1", self.method, self.path)?;
        writeln!(f, "Host: {}", self.host)?;
        for (name, value) in self.redacted_headers() {
            writeln!(f, "{name}: {value}")?;
        }
        writeln!(f)?;
        write!(f, "{}", self.body)
    }
}

/// An error converting an [`HttpRequest`] for use with `reqwest`.
#[cfg(feature = "reqwest")]
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// The method, URI or headers are invalid.
    #[error("invalid HTTP request")]
    Http(#[source] http::Error),
    /// The HTTP request could not be represented by `reqwest`.
    #[error("failed to convert HTTP request to reqwest")]
    Reqwest(#[source] reqwest::Error),
}

#[cfg(feature = "reqwest")]
impl HttpRequest {
    /// Validates the request and marks credentials as sensitive for `reqwest`.
    fn try_into_http(self) -> Result<http::Request<String>, RequestError> {
        let mut request = http::Request::builder()
            .method(self.method)
            .uri(format!("https://{}{}", self.host, self.path))
            .body(self.body)
            .map_err(RequestError::Http)?;
        for (name, value) in self.headers {
            let name =
                http::HeaderName::try_from(name).map_err(|e| RequestError::Http(e.into()))?;
            let mut value = http::HeaderValue::try_from(value.as_ref())
                .map_err(|e| RequestError::Http(e.into()))?;
            value.set_sensitive(is_sensitive_header(name.as_str()));
            request.headers_mut().insert(name, value);
        }
        Ok(request)
    }

    /// Converts the request to a [`reqwest::Request`].
    ///
    /// Requires the `reqwest` feature.
    pub fn try_into_reqwest(self) -> Result<reqwest::Request, RequestError> {
        self.try_into()
    }

    /// Validates the request and creates a [`reqwest::RequestBuilder`].
    ///
    /// Requires the `reqwest` feature.
    pub fn try_into_reqwest_builder(
        self,
        client: &reqwest::Client,
    ) -> Result<reqwest::RequestBuilder, RequestError> {
        Ok(reqwest::RequestBuilder::from_parts(
            client.clone(),
            self.try_into_reqwest()?,
        ))
    }

    /// Converts the request to a [`reqwest::blocking::Request`].
    ///
    /// Requires the `reqwest-blocking` feature.
    #[cfg(feature = "reqwest-blocking")]
    pub fn try_into_reqwest_blocking(self) -> Result<reqwest::blocking::Request, RequestError> {
        self.try_into()
    }
}

#[cfg(feature = "reqwest")]
impl TryFrom<HttpRequest> for reqwest::Request {
    type Error = RequestError;

    fn try_from(request: HttpRequest) -> Result<Self, Self::Error> {
        Self::try_from(request.try_into_http()?).map_err(RequestError::Reqwest)
    }
}

#[cfg(feature = "reqwest-blocking")]
impl TryFrom<HttpRequest> for reqwest::blocking::Request {
    type Error = RequestError;

    fn try_from(request: HttpRequest) -> Result<Self, Self::Error> {
        Self::try_from(request.try_into_http()?).map_err(RequestError::Reqwest)
    }
}

#[cfg(test)]
mod tests {
    use super::HttpRequest;
    #[cfg(feature = "reqwest")]
    use super::RequestError;

    /// Builds a request with both public and sensitive headers.
    fn request() -> HttpRequest {
        HttpRequest {
            host: "api.anthropic.com".into(),
            path: "/v1/messages".into(),
            method: "POST",
            headers: vec![
                ("content-type", "application/json".into()),
                ("X-API-Key", "secret-key".into()),
                ("authorization", "Bearer secret-token".into()),
                ("Proxy-Authorization", "Basic secret-proxy".into()),
                ("Cookie", "session=secret-cookie".into()),
                ("Set-Cookie", "session=secret-session".into()),
            ],
            body: r#"{"messages":[]}"#.into(),
        }
    }

    #[test]
    fn formatting_redacts_credentials_but_render_headers_keeps_them() {
        let request = request();
        for output in [format!("{request}"), format!("{request:?}")] {
            assert!(!output.contains("secret"));
            assert!(output.contains("X-API-Key"));
            assert!(output.contains("application/json"));
        }
        assert!(request.render_headers().contains("X-API-Key: secret-key"));
    }

    /// Checks that conversion preserves headers and marks only credentials.
    #[cfg(feature = "reqwest")]
    fn assert_headers(headers: &http::HeaderMap) {
        for (name, value) in request().headers {
            assert_eq!(headers[name], value.as_ref());
            assert_eq!(headers[name].is_sensitive(), name != "content-type");
        }
    }

    #[cfg(feature = "reqwest")]
    #[test]
    fn converts_to_reqwest_request_and_builder() {
        let direct = reqwest::Request::try_from(request()).expect("valid request");
        let built = request()
            .try_into_reqwest_builder(&reqwest::Client::new())
            .expect("valid request")
            .build()
            .expect("valid builder");
        for converted in [direct, built] {
            assert_eq!(converted.method(), http::Method::POST);
            assert_eq!(
                converted.url().as_str(),
                "https://api.anthropic.com/v1/messages"
            );
            assert_headers(converted.headers());
            let body = converted.body().expect("request body");
            assert_eq!(body.as_bytes(), Some(request().body.as_bytes()));
        }
    }

    #[cfg(feature = "reqwest-blocking")]
    #[test]
    fn converts_to_blocking_request() {
        let converted = request()
            .try_into_reqwest_blocking()
            .expect("valid request");
        assert_headers(converted.headers());
        let body = converted.body().expect("request body");
        assert_eq!(body.as_bytes(), Some(request().body.as_bytes()));
    }

    #[cfg(feature = "reqwest")]
    #[test]
    fn a_replacement_credential_is_not_sent_alongside_the_original() {
        let mut request = request();
        request.headers.push(("x-api-key", "replacement".into()));
        let converted = request.try_into_reqwest().expect("valid request");
        let mut keys = converted.headers().get_all("x-api-key").iter();
        assert_eq!(keys.next().expect("credential"), "replacement");
        assert!(keys.next().is_none());
    }

    #[cfg(feature = "reqwest")]
    #[test]
    fn rejects_invalid_credentials_before_returning_a_builder() {
        let mut request = request();
        request.headers.push(("x-api-key", "invalid\nkey".into()));
        assert!(matches!(
            request.try_into_reqwest_builder(&reqwest::Client::new()),
            Err(RequestError::Http(error)) if error.is::<http::header::InvalidHeaderValue>()
        ));
    }
}
