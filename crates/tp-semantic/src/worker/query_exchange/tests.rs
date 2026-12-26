use super::*;
use tp_kernel::coded_error::ErrorCode;

fn reply(
    stream: &mut UnixStream,
    stage: &QueryDeadline,
    wait: &mut Option<WorkerWait>,
) -> Result<WorkerReply> {
    let queued = stage.capped(QUEUE_LIMIT);
    let socket = QuerySocket {
        stream,
        deadline: &queued,
    };
    receive(socket, Instant::now(), stage, wait)
}

#[test]
fn a_loading_or_busy_worker_returns_the_rejection_without_an_execution_wait() -> Result<()> {
    for message in ["semantic_loading: warming", "semantic_busy: queue full"] {
        let (mut worker, mut client) = UnixStream::pair()?;
        protocol::write_reply(
            &mut worker,
            &WorkerReply::Error {
                message: message.into(),
            },
        )?;
        let mut wait = None;
        let error = reply(&mut client, &QueryDeadline::start(), &mut wait).unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(wait.unwrap().worker_us.is_none());
    }
    Ok(())
}

#[test]
fn a_stalled_queue_expires_before_the_scoring_budget() -> Result<()> {
    let (_worker, mut client) = UnixStream::pair()?;
    let stage = QueryDeadline::after(super::super::RERANK_DEADLINE);
    let mut wait = None;
    let error = reply(&mut client, &stage, &mut wait).unwrap_err();
    assert!(ErrorCode::SemanticTimeout.matches(&error), "{error}");
    assert!(stage.remaining() > super::super::RERANK_DEADLINE / 2);
    let wait = wait.unwrap();
    assert!(wait.queue_us > 0);
    assert_eq!(wait.worker_us, None);
    Ok(())
}

#[test]
fn dispatch_does_not_restart_the_deadline_or_lose_timeout_attribution() -> Result<()> {
    let (mut worker, mut client) = UnixStream::pair()?;
    protocol::write_reply(&mut worker, &WorkerReply::Executing)?;
    let stage = QueryDeadline::after(Duration::from_millis(50));
    let mut wait = None;
    let error = reply(&mut client, &stage, &mut wait).unwrap_err();
    assert!(ErrorCode::SemanticTimeout.matches(&error), "{error}");
    assert!(wait.unwrap().worker_us.is_some_and(|us| us > 0));
    Ok(())
}

#[test]
fn a_score_reply_requires_dispatch_and_records_both_intervals() -> Result<()> {
    let scores = WorkerReply::Scores { values: vec![1.] };
    let (mut worker, mut client) = UnixStream::pair()?;
    protocol::write_reply(&mut worker, &scores)?;
    let mut wait = None;
    let error = reply(&mut client, &QueryDeadline::start(), &mut wait).unwrap_err();
    assert!(ErrorCode::SemanticWorker.matches(&error), "{error}");

    let (mut worker, mut client) = UnixStream::pair()?;
    protocol::write_reply(&mut worker, &WorkerReply::Executing)?;
    protocol::write_reply(&mut worker, &scores)?;
    let result = reply(&mut client, &QueryDeadline::start(), &mut wait)?;
    assert!(matches!(result, WorkerReply::Scores { values } if values == [1.]));
    let json = serde_json::to_value(wait)?;
    assert!(json["queue_us"].is_u64());
    assert!(json["worker_us"].is_u64());
    Ok(())
}
