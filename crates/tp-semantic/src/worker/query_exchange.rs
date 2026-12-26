//! Query-only exchanges use one stage deadline and a shorter wait for dispatch.
//! Control operations and background preparation have separate timing contracts.
use super::{
    QUEUE_LIMIT, RequestClass,
    client::{IO_SLICE, connect},
    lease,
    protocol::{self, WorkerCommand, WorkerReply},
    request_clock::RequestClock,
};
use crate::{Embedding, runtime_config::InferenceConfig, semantic_error::Result};
use std::{
    io::{self, ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};
use tp_kernel::coded_error::relayed_error;
use tp_runtime::query_deadline::{QueryDeadline, WorkerWait};

pub(crate) fn embed(
    root: &Path,
    text: &str,
    deadline: &QueryDeadline,
    wait: &mut Option<WorkerWait>,
) -> Result<Embedding> {
    let reply = exchange(root, deadline, wait, |deadline_ms| WorkerCommand::Embed {
        class: RequestClass::Query,
        root_id: root.to_string_lossy().into_owned(),
        texts: vec![text.to_owned()],
        deadline_ms,
    })?;
    if let WorkerReply::Embeddings { values } = reply
        && let [vector] = values.as_slice()
    {
        return Embedding::from_values(vector);
    }
    Err(coded!(SemanticWorker, "expected one query embedding").into())
}

pub(crate) fn rerank(
    root: &Path,
    query: &str,
    documents: &[String],
    deadline: &QueryDeadline,
    wait: &mut Option<WorkerWait>,
) -> Result<Vec<f32>> {
    protocol::validate_rerank_inputs(query, documents)?;
    let reply = exchange(root, deadline, wait, |deadline_ms| WorkerCommand::Rerank {
        root_id: root.to_string_lossy().into_owned(),
        query: query.to_owned(),
        documents: documents.to_vec(),
        deadline_ms,
    })?;
    match reply {
        WorkerReply::Scores { values } => Ok(values),
        _ => Err(coded!(RerankWorker, "invalid rerank response").into()),
    }
}

fn exchange(
    root: &Path,
    deadline: &QueryDeadline,
    wait: &mut Option<WorkerWait>,
    command: impl FnOnce(u64) -> WorkerCommand,
) -> Result<WorkerReply> {
    let config = InferenceConfig::load()?;
    let cache = lease::worker_cache_dir()?;
    let clock = RequestClock::until(&config, deadline)?;
    let request = clock.request(command(clock.unix_deadline_ms()?));
    let queued = deadline.capped(QUEUE_LIMIT);
    let started = Instant::now();
    if queued.expired() {
        return Err(coded!(SemanticTimeout, "query expired before worker request").into());
    }
    let mut stream = match connect(&cache, queued.expires_at()) {
        Ok(stream) => stream,
        Err(error) => {
            *wait = Some(queue_wait(started));
            if queued.expired() {
                return Err(coded!(SemanticTimeout, "worker connection timed out").into());
            }
            return match error.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
                    super::request_start(root, &config, &cache, Duration::from_secs(1))?;
                    Err(coded!(SemanticLoading, "inference worker is starting").into())
                }
                ErrorKind::WouldBlock => {
                    Err(coded!(SemanticBusy, "inference worker backlog full").into())
                }
                _ => Err(error.into()),
            };
        }
    };
    let mut socket = QuerySocket {
        stream: &mut stream,
        deadline: &queued,
    };
    let sent = protocol::write_request_with_deadline(&mut socket, &request, queued.expires_at());
    if let Err(error) = sent {
        *wait = Some(queue_wait(started));
        if queued.expired() {
            return Err(coded!(SemanticTimeout, "worker send timed out").into());
        }
        return Err(error);
    }
    receive(socket, started, deadline, wait)
}

fn queue_wait(started: Instant) -> WorkerWait {
    WorkerWait {
        queue_us: started.elapsed().as_micros().min(u64::MAX as u128) as u64,
        worker_us: None,
    }
}

/// A rejection is final. Only an explicit dispatch marker permits a second frame.
fn receive<'a>(
    mut socket: QuerySocket<'a>,
    started: Instant,
    deadline: &'a QueryDeadline,
    wait: &mut Option<WorkerWait>,
) -> Result<WorkerReply> {
    let queue_end = socket.deadline.expires_at();
    let first = protocol::read_reply_with_deadline(&mut socket, queue_end);
    let timing = wait.insert(queue_wait(started));
    if socket.deadline.expired() {
        return Err(coded!(SemanticTimeout, "inference queue wait expired").into());
    }
    match first? {
        WorkerReply::Executing => {}
        WorkerReply::Error { message } => return Err(relayed_error(message).into()),
        _ => return Err(coded!(SemanticWorker, "missing dispatch marker").into()),
    }
    let dispatched = Instant::now();
    socket.deadline = deadline;
    let reply = protocol::read_reply_with_deadline(&mut socket, deadline.expires_at());
    timing.worker_us = Some(dispatched.elapsed().as_micros().min(u64::MAX as u128) as u64);
    if deadline.expired() {
        return Err(coded!(SemanticTimeout, "inference worker wait expired").into());
    }
    match reply? {
        WorkerReply::Error { message } => Err(relayed_error(message).into()),
        other => Ok(other),
    }
}

/// Recompute the remaining timeout on every syscall, including partial frames.
struct QuerySocket<'a> {
    stream: &'a mut UnixStream,
    deadline: &'a QueryDeadline,
}

impl QuerySocket<'_> {
    fn timeout(&self) -> io::Result<Duration> {
        let left = self.deadline.cap(IO_SLICE);
        if left.is_zero() {
            return Err(io::Error::other("worker request expired or cancelled"));
        }
        Ok(left)
    }
}

impl Read for QuerySocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.timeout()?))?;
        self.stream.read(buf)
    }
}

impl Write for QuerySocket<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.timeout()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests;
