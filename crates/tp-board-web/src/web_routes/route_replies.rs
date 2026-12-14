//! Reply writers: JSON results and board/HTTP error envelopes.
use super::super::http_wire::{self, HttpError};
use std::net::TcpStream;
use tp_board_domain::board_protocol::{BoardError, BoardErrorCode};

pub(super) fn send_json_result(
    stream: &mut TcpStream,
    result: Result<impl serde::Serialize, BoardError>,
) -> u16 {
    match result {
        Ok(value) => match serde_json::to_vec(&value) {
            Ok(body) => {
                let _ = http_wire::send_response(stream, 200, "application/json", &body);
                200
            }
            Err(error) => send_error(stream, 503, "board_unavailable", &error.to_string()),
        },
        Err(error) => send_board_error(stream, &error),
    }
}

pub(super) fn send_board_error(stream: &mut TcpStream, error: &BoardError) -> u16 {
    let status = match error.code {
        BoardErrorCode::StaleRevision | BoardErrorCode::ClaimConflict => 409,
        BoardErrorCode::BoardUnavailable
        | BoardErrorCode::DatabaseLocked
        | BoardErrorCode::DaemonBusy
        | BoardErrorCode::BoardRemoteUnsupported => 503,
        _ => 400,
    };
    send_error(stream, status, error.code.as_str(), &error.message)
}

pub(super) fn send_http_error(stream: &mut TcpStream, error: &HttpError) -> u16 {
    let code = match error.status {
        403 => "forbidden",
        408 => "timed_out",
        413 => "invalid_body",
        421 => "misdirected_request",
        _ => "invalid_options",
    };
    if error.status == 405 {
        let body = error_envelope_body(code, error.message);
        let _ = http_wire::send_method_refusal(stream, &body, error.allow.unwrap_or("GET, POST"));
        return error.status;
    }
    send_error(stream, error.status, code, error.message)
}

pub(super) fn send_error(stream: &mut TcpStream, status: u16, code: &str, message: &str) -> u16 {
    let body = error_envelope_body(code, message);
    if status == 503 {
        let _ = http_wire::send_unavailable(stream, 1, &body);
    } else {
        let _ = http_wire::send_response(stream, status, "application/json", &body);
    }
    status
}

fn error_envelope_body(code: &str, message: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "error": { "code": code, "message": message } }))
        .unwrap_or_else(|_| {
            br#"{"error":{"code":"board_unavailable","message":"error serialization failed"}}"#
                .to_vec()
        })
}
