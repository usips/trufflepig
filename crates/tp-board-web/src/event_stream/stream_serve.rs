//! One stream thread per subscriber: replay, ingest frames, and keepalive.
use super::super::http_audit::HttpAudit;
use super::{
    AHEAD_CURSOR_GRACE, EventStreams, KEEPALIVE_INTERVAL, Resync, SEND_DEADLINE, StreamRequest,
    event_frame,
    event_ring::Drain,
    sequence_poller::{POLL_INTERVAL, WakeResult},
    stream_socket,
};
use std::{
    io,
    net::TcpStream,
    sync::Arc,
    time::{Duration, Instant},
};
use tp_board_domain::{board_ids::EventSeq, board_protocol::BoardErrorCode};

enum StreamStart {
    Ready,
    Replied,
}

enum StreamStep {
    Continue,
    Stop,
}

impl EventStreams {
    pub(super) fn serve(
        &self,
        mut socket: TcpStream,
        request: StreamRequest,
        mut audit: Option<HttpAudit>,
    ) -> io::Result<()> {
        if matches!(
            self.prepare_stream(&mut socket, request, audit.as_mut())?,
            StreamStart::Replied
        ) {
            return Ok(());
        }
        // The lease keeps relevance reads alive; the poke wakes the filler to
        // annotate the window before this subscriber's first drain needs it.
        let _plan_lease = request.plan.map(|plan| {
            let lease = self.ring.subscribe_plan(plan);
            self.wake.poke();
            lease
        });
        let mut ingest_after = self.ingest_replay_start();
        let mut cursor = request.after;
        let mut last_send = Instant::now();
        let mut ahead_since: Option<Instant> = None;
        let mut recovering_since: Option<Instant> = None;
        loop {
            if !self.wake.available() {
                return Ok(());
            }
            match self.ring.drain(cursor, request.plan) {
                Drain::Stopped | Drain::PlanFailed => return Ok(()),
                Drain::Unavailable => {
                    // A wake outage closes promptly; a recovered poller
                    // republishes the ring within moments, so bridge that window.
                    if !self.wake.available() {
                        return Ok(());
                    }
                    let waited = *recovering_since.get_or_insert_with(Instant::now);
                    let remaining = AHEAD_CURSOR_GRACE.saturating_sub(waited.elapsed());
                    if remaining.is_zero() {
                        return Ok(());
                    }
                    self.ring.wait_recovery(remaining);
                }
                Drain::Gap { latest } => {
                    let frame = event_frame(
                        "resync",
                        None,
                        &Resync {
                            reason: "replay_gap",
                            latest,
                        },
                    )?;
                    return stream_socket::send(&mut socket, &frame, SEND_DEADLINE);
                }
                Drain::Ahead { latest, generation } => {
                    if matches!(
                        self.handle_ahead_cursor(
                            &mut socket,
                            cursor,
                            latest,
                            generation,
                            &mut ahead_since,
                        )?,
                        StreamStep::Stop
                    ) {
                        return Ok(());
                    }
                }
                Drain::PendingPlan { generation } => {
                    match self.ring.wait(generation, POLL_INTERVAL) {
                        WakeResult::Unavailable | WakeResult::Stopped => return Ok(()),
                        WakeResult::Changed | WakeResult::Timeout => {}
                    }
                }
                Drain::Frames {
                    frames,
                    cursor: target,
                    generation,
                } => {
                    ahead_since = None;
                    recovering_since = None;
                    cursor = target;
                    if matches!(
                        self.deliver_frames_and_wait(
                            &mut socket,
                            &frames,
                            generation,
                            &mut ingest_after,
                            &mut last_send,
                        )?,
                        StreamStep::Stop
                    ) {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn prepare_stream(
        &self,
        socket: &mut TcpStream,
        request: StreamRequest,
        mut audit: Option<&mut HttpAudit>,
    ) -> io::Result<StreamStart> {
        // A poller lost between reserve and serve still answers: an empty
        // reply would read as a dropped connection, not a retryable outage.
        if !self.wake.available() {
            let result = unavailable_reply(socket);
            if let Some(audit) = audit.as_deref_mut() {
                audit.finish(if result.is_ok() { 503 } else { 500 });
            }
            result?;
            return Ok(StreamStart::Replied);
        }
        if let Some(plan) = request.plan {
            // Unknown plans are rejected before any 200: a 200-then-close
            // would reconnect forever. Other read errors fall through to
            // the filler's availability handling below.
            match (self.reader)(EventSeq::new(0), Some(plan), 1) {
                Err(error) if error.code == BoardErrorCode::InvalidReference => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "error": { "code": error.code.as_str(), "message": error.message }
                    }))
                    .map_err(io::Error::other)?;
                    let result = super::super::http_wire::send_response(
                        socket,
                        404,
                        "application/json",
                        &body,
                    );
                    if let Some(audit) = audit.as_deref_mut() {
                        audit.finish(if result.is_ok() { 404 } else { 500 });
                    }
                    result?;
                    return Ok(StreamStart::Replied);
                }
                _ => {}
            }
        }
        socket.set_nodelay(true)?;
        socket.set_read_timeout(Some(Duration::from_millis(1)))?;
        stream_socket::send(socket, stream_socket::RESPONSE_HEADERS, SEND_DEADLINE)?;
        if let Some(audit) = audit {
            audit.finish(200);
        }
        Ok(StreamStart::Ready)
    }

    fn handle_ahead_cursor(
        &self,
        socket: &mut TcpStream,
        cursor: EventSeq,
        latest: EventSeq,
        generation: u64,
        ahead_since: &mut Option<Instant>,
    ) -> io::Result<StreamStep> {
        let waited = *ahead_since.get_or_insert_with(Instant::now);
        let remaining = AHEAD_CURSOR_GRACE.saturating_sub(waited.elapsed());
        if remaining.is_zero() {
            // Contention can starve the filler past the grace while fresh writes
            // wait; poke it awake, then re-read the watermark directly from the
            // feed before declaring a genuinely ahead cursor.
            self.wake.poke();
            let fresh = (self.reader)(cursor, None, 1)
                .map(|batch| batch.latest)
                .unwrap_or(latest);
            if fresh >= cursor {
                *ahead_since = None;
                return Ok(StreamStep::Continue);
            }
            let frame = event_frame(
                "resync",
                None,
                &Resync {
                    reason: "cursor_ahead",
                    latest,
                },
            )?;
            stream_socket::send(socket, &frame, SEND_DEADLINE)?;
            return Ok(StreamStep::Stop);
        }
        match self.ring.wait(generation, remaining.min(POLL_INTERVAL)) {
            WakeResult::Unavailable | WakeResult::Stopped => Ok(StreamStep::Stop),
            WakeResult::Changed | WakeResult::Timeout => Ok(StreamStep::Continue),
        }
    }

    fn deliver_frames_and_wait(
        &self,
        socket: &mut TcpStream,
        frames: &[Arc<[u8]>],
        generation: u64,
        ingest_after: &mut u64,
        last_send: &mut Instant,
    ) -> io::Result<StreamStep> {
        for frame in frames {
            if !self.wake.available() {
                return Ok(StreamStep::Stop);
            }
            stream_socket::send(socket, frame, SEND_DEADLINE)?;
            *last_send = Instant::now();
        }
        loop {
            if !stream_socket::peer_connected(socket)? {
                return Ok(StreamStep::Stop);
            }
            *ingest_after = self.send_ingest_frames(socket, *ingest_after)?;
            if last_send.elapsed() >= KEEPALIVE_INTERVAL {
                stream_socket::send(socket, b": keepalive\n\n", SEND_DEADLINE)?;
                *last_send = Instant::now();
            }
            let timeout = KEEPALIVE_INTERVAL
                .saturating_sub(last_send.elapsed())
                .min(POLL_INTERVAL);
            match self.ring.wait(generation, timeout) {
                WakeResult::Changed => return Ok(StreamStep::Continue),
                WakeResult::Timeout => {}
                WakeResult::Unavailable | WakeResult::Stopped => return Ok(StreamStep::Stop),
            }
        }
    }
}

/// Pre-200 refusal for a poller lost after admission; matches the route 503
/// envelope so reconnecting subscribers back off instead of spinning.
fn unavailable_reply(socket: &mut TcpStream) -> io::Result<()> {
    let body = serde_json::to_vec(&serde_json::json!({
        "error": {
            "code": "board_unavailable",
            "message": "event sequence poller unavailable",
        }
    }))
    .map_err(io::Error::other)?;
    super::super::http_wire::send_unavailable(socket, 1, &body)
}
