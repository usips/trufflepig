//! Listener ownership probe: challenge the endpoint and verify its proof.
//! Posts a fresh nonce to the unauthenticated challenge route and checks the
//! token-keyed HMAC, so callers never send the token itself.

use super::http_wire;
use crate::{
    board_web_error::{BoardWebContext, BoardWebError, Result},
    web_guard::{ChallengeNonce, WebGuard},
};
use std::{
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tp_board_domain::board_protocol::BOARD_API;
use tp_kernel::coded_error::{CodedContext, CodedFailureContext};

/// Verify the listener holds our token without ever sending it: POST a random
/// nonce to the unauthenticated challenge route and check the HMAC proof.
pub(super) fn probe(address: SocketAddr, guard: &WebGuard, expires: Instant) -> Result<()> {
    let nonce = ChallengeNonce::generate()
        .with_coded_cause(|| coded!(BoardUnavailable, "web challenge failed"))?;
    let mut socket = TcpStream::connect_timeout(&probe_address(address), remaining(expires)?)?;
    let body = serde_json::to_vec(&serde_json::json!({
        "api": BOARD_API,
        "nonce": nonce.to_hex(),
    }))?;
    let headers = format!(
        concat!(
            "POST /api/v1/challenge HTTP/1.1\r\n",
            "Host: {}\r\n",
            "Origin: {}\r\n",
            "Content-Type: application/json\r\n",
            "Content-Length: {}\r\n",
            "Connection: close\r\n\r\n"
        ),
        guard.authority(),
        guard.origin(),
        body.len(),
    );
    write_before(&mut socket, headers.as_bytes(), expires)?;
    write_before(&mut socket, &body, expires)?;
    let reply = read_response(&mut socket, expires, |socket, timeout| {
        socket.set_read_timeout(Some(timeout))
    })?;
    let value: serde_json::Value = serde_json::from_slice(&reply)?;
    if value["api"].as_u64() != Some(u64::from(BOARD_API)) {
        return Err(coded!(
            BoardUnavailable,
            "web listener answered with an incompatible api version"
        )
        .into());
    }
    let proof = value["proof"].as_str().with_coded_context(|| {
        coded!(
            BoardUnavailable,
            "web listener answered without an ownership proof"
        )
    })?;
    if !guard.challenge_matches(&nonce, proof) {
        return Err(coded!(
            BoardUnavailable,
            "web listener failed the ownership challenge"
        )
        .into());
    }
    Ok(())
}

pub(super) fn probe_address(address: SocketAddr) -> SocketAddr {
    if matches!(address.ip(), IpAddr::V4(ip) if ip.is_unspecified()) {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), address.port())
    } else {
        address
    }
}

fn remaining(expires: Instant) -> io::Result<Duration> {
    let duration = expires.saturating_duration_since(Instant::now());
    if duration.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "web listener probe timed out",
        ));
    }
    Ok(duration)
}

fn write_before(socket: &mut TcpStream, mut bytes: &[u8], expires: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        socket.set_write_timeout(Some(remaining(expires)?))?;
        let count = socket.write(bytes)?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "web listener closed",
            ));
        }
        bytes = &bytes[count..];
    }
    Ok(())
}

pub(super) fn read_response<R: io::Read>(
    reader: &mut R,
    expires: Instant,
    mut set_read_timeout: impl FnMut(&R, Duration) -> io::Result<()>,
) -> Result<Vec<u8>> {
    let mut buffered = Vec::with_capacity(4096);
    let header_end = loop {
        if let Some(start) = buffered.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break start + 4;
        }
        if buffered.len() >= http_wire::HEADER_LIMIT {
            return Err(BoardWebError::msg("web response headers too large"));
        }
        read_chunk(reader, &mut buffered, expires, &mut set_read_timeout)?;
    };
    if header_end > http_wire::HEADER_LIMIT {
        return Err(BoardWebError::msg("web response headers too large"));
    }
    let headers = std::str::from_utf8(&buffered[..header_end])?;
    let mut lines = headers.split("\r\n");
    if !lines
        .next()
        .is_some_and(|line| line.starts_with("HTTP/1.1 200 "))
    {
        return Err(BoardWebError::msg(
            "web listener rejected the ownership challenge",
        ));
    }
    let mut length = None;
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .context("invalid web response header")?;
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(BoardWebError::msg("unexpected streaming web response"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(BoardWebError::msg("duplicate web response length"));
            }
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(BoardWebError::msg("invalid web response length"));
            }
            length = Some(value.parse::<usize>()?);
        }
    }
    let length = length.context("web response length required")?;
    if length > http_wire::BODY_LIMIT {
        return Err(BoardWebError::msg("web response body too large"));
    }
    let end = header_end + length;
    while buffered.len() < end {
        read_chunk(reader, &mut buffered, expires, &mut set_read_timeout)?;
    }
    if buffered.len() != end {
        return Err(BoardWebError::msg("unexpected trailing web response bytes"));
    }
    Ok(buffered[header_end..].to_vec())
}

fn read_chunk<R: io::Read>(
    reader: &mut R,
    buffered: &mut Vec<u8>,
    expires: Instant,
    set_read_timeout: &mut impl FnMut(&R, Duration) -> io::Result<()>,
) -> Result<()> {
    set_read_timeout(reader, remaining(expires)?)?;
    let mut chunk = [0; 4096];
    let count = http_wire::read_ignoring_interrupts(reader, &mut chunk)?;
    if count == 0 {
        return Err(BoardWebError::msg(
            "web listener closed before readiness reply",
        ));
    }
    buffered.extend_from_slice(&chunk[..count]);
    Ok(())
}
