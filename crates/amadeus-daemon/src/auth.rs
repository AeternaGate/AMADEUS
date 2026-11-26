use http::{Response, StatusCode, header};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as WsResponse};

use amadeus_ipc::{AuthReject, validate_upgrade_headers};

#[allow(clippy::result_large_err)]
pub async fn accept_authenticated_ws(
    stream: TcpStream,
    expected_token: String,
) -> Result<WebSocketStream<TcpStream>, WsError> {
    tokio_tungstenite::accept_hdr_async(stream, move |req: &Request, resp: WsResponse| {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .map(|v| v.to_str().unwrap_or("<non-utf8>"));

        let mut auth_headers = req.headers().get_all(header::AUTHORIZATION).iter();
        let authorization = match (auth_headers.next(), auth_headers.next()) {
            (None, _) => None,
            (Some(val), None) => Some(val.to_str().unwrap_or("")),
            (Some(_), Some(_)) => Some(""),
        };

        match validate_upgrade_headers(origin, authorization, &expected_token) {
            Ok(()) => Ok(resp),
            Err(AuthReject::Forbidden403) => Err(Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("Forbidden: Origin header is not allowed".to_string()))
                .expect("valid 403 response")),
            Err(AuthReject::Unauthorized401) => Err(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(header::WWW_AUTHENTICATE, "Bearer")
                .body(Some("Unauthorized".to_string()))
                .expect("valid 401 response")),
        }
    })
    .await
}
