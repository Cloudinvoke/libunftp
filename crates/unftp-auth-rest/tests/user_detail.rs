//! Exercise the public provider against a loopback endpoint, including HTTP framing that the
//! size and timeout checks must handle before calling an application decoder.

use hyper::header::{AUTHORIZATION, HeaderValue};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use unftp_auth_rest::{RestUserDetailProviderBuilder, RestUserDetailProviderConfigError};
use unftp_core::auth::{DefaultUser, Principal, UserDetailError, UserDetailProvider};

fn principal(username: &str) -> Principal {
    Principal { username: username.into() }
}

fn decode(_: &Principal, body: &[u8]) -> Result<DefaultUser, UserDetailError> {
    serde_json::from_slice::<serde_json::Value>(body)
        .map(|_| DefaultUser)
        .map_err(|error| UserDetailError::with_source("invalid account JSON", error))
}

async fn read_request(socket: &mut BufReader<TcpStream>) -> String {
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(socket.read_line(&mut request).await.unwrap(), 0, "incomplete request: {request:?}");
    }
    request
}

/// Hold the socket open after sending the response so timeout tests can stall partway through
/// the body without a sleep or an EOF race.
async fn endpoint(response: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        read_request(&mut socket).await;
        socket.write_all(response.as_bytes()).await.unwrap();
        let _ = socket.read_u8().await;
    });
    format!("http://{address}/users/")
}

#[tokio::test]
async fn encodes_username_redacts_headers_and_reuses_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let token = "Bearer disposable-test-token";
    let server = tokio::spawn(async move {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        // Both requests must use this socket. Reserved characters and an existing percent
        // escape are sent as data, and the non-ASCII name is UTF-8 percent encoded.
        for target in ["a.smith%20%2F%E9%9B%AA%3F%23%2B%252F", "%2E%2E"] {
            let request = read_request(&mut socket).await;
            assert!(request.starts_with(&format!("GET /users/{target} HTTP/1.1\r\n")), "{request}");
            assert!(request.contains(&format!("\r\nauthorization: {token}\r\n")), "{request}");
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
        }
    });

    let provider = RestUserDetailProviderBuilder::new(format!("http://{address}/users/"))
        .with_header(AUTHORIZATION, HeaderValue::from_static(token))
        .build(|principal, body| {
            assert!(matches!(principal.username.as_str(), "a.smith /雪?#+%2F" | ".."));
            decode(principal, body)
        })
        .unwrap();
    assert!(!format!("{provider:?}").contains(token));
    for name in ["a.smith /雪?#+%2F", ".."] {
        assert_eq!(provider.provide_user_detail(&principal(name)).await.unwrap(), DefaultUser);
    }
    server.await.unwrap();
}

#[tokio::test]
async fn appends_username_to_query_value() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let request = read_request(&mut socket).await;
        assert!(request.starts_with("GET /users?active=true&name=a%26b%3Dc HTTP/1.1\r\n"), "{request}");
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
    });
    let provider = RestUserDetailProviderBuilder::new(format!("http://{address}/users?active=true&name="))
        .build(decode)
        .unwrap();
    assert_eq!(provider.provide_user_detail(&principal("a&b=c")).await.unwrap(), DefaultUser);
    server.await.unwrap();
}

#[tokio::test]
async fn checks_status_before_decoding() {
    for (status, is_missing) in [
        ("404 Not Found", true),
        ("401 Unauthorized", false),
        ("302 Found", false),
        ("503 Unavailable", false),
    ] {
        // The body is deliberately incomplete. Status must be handled without waiting for it.
        let url = endpoint(format!("HTTP/1.1 {status}\r\nContent-Length: 100\r\n\r\n")).await;
        let provider = RestUserDetailProviderBuilder::new(url).build(decode).unwrap();
        let error = provider.provide_user_detail(&principal("alice")).await.unwrap_err();
        if is_missing {
            assert!(matches!(error, UserDetailError::UserNotFound { username } if username == "alice"));
        } else {
            assert!(error.to_string().contains(&format!("HTTP {}", &status[..3])), "{error}");
        }
    }
}

#[tokio::test]
async fn rejects_malformed_success_response() {
    let url = endpoint("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{".into()).await;
    let provider = RestUserDetailProviderBuilder::new(url).build(decode).unwrap();
    let error = provider.provide_user_detail(&principal("alice")).await.unwrap_err();
    assert!(error.to_string().contains("invalid account JSON"), "{error}");
}

#[tokio::test]
async fn times_out_while_reading_the_body() {
    let url = endpoint("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{".into()).await;
    let provider = RestUserDetailProviderBuilder::new(url)
        .with_timeout(Duration::from_millis(200))
        .build(|_, _| -> Result<DefaultUser, _> { panic!("decoder called before the body completed") })
        .unwrap();
    let error = provider.provide_user_detail(&principal("alice")).await.unwrap_err();
    assert!(error.to_string().contains("timed out"), "{error}");
}

#[tokio::test]
async fn limits_content_length_and_chunked_bodies() {
    for response in [
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n{}  ",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n2\r\n  \r\n0\r\n\r\n",
    ] {
        let url = endpoint(response.into()).await;
        let provider = RestUserDetailProviderBuilder::new(url)
            .with_max_response_bytes(3)
            .build(|_, _| -> Result<DefaultUser, _> { panic!("decoder called with an oversized body") })
            .unwrap();
        let error = provider.provide_user_detail(&principal("alice")).await.unwrap_err();
        assert!(error.to_string().contains("response exceeds 3 bytes"), "{error}");
    }
}

#[test]
fn rejects_invalid_configuration_at_build_time() {
    use RestUserDetailProviderConfigError::*;
    for url in [
        "/users/",
        "file:///users/",
        "https://user:password@localhost/users/",
        "https://localhost/users/#fragment",
    ] {
        assert!(matches!(RestUserDetailProviderBuilder::new(url).build(decode), Err(InvalidEndpoint)));
    }
    let url = "http://localhost/users/";
    assert!(matches!(
        RestUserDetailProviderBuilder::new(url).with_timeout(Duration::ZERO).build(decode),
        Err(ZeroTimeout)
    ));
    assert!(matches!(
        RestUserDetailProviderBuilder::new(url).with_max_response_bytes(0).build(decode),
        Err(ZeroResponseLimit)
    ));
}

#[tokio::test]
async fn the_principal_has_the_name_that_the_client_sent() {
    use unftp_core::auth::{Authenticator, Credentials};

    let body = r#"{"status":"success"}"#;
    let url = endpoint(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())).await;
    let authenticator = unftp_auth_rest::Builder::new()
        .with_username_placeholder("{USER}".to_string())
        .with_url(url)
        .with_method(hyper::Method::GET)
        .with_body(r#"{"username":"{USER}"}"#.to_string())
        .with_selector("/status".to_string())
        .with_regex("success".to_string())
        .build()
        .unwrap();
    // In the request body these characters are escaped.
    let username = r#"dom\al"ice"#;
    let principal = authenticator.authenticate(username, &Credentials::from("secret")).await.unwrap();
    assert_eq!(principal.username, username);
}
