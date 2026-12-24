use super::*;

/// A handler that is never allowed to reconcile.
struct QueuedDaemon {
    asked: mpsc::SyncSender<()>,
    ended: mpsc::SyncSender<()>,
}

impl DaemonHandler for QueuedDaemon {
    fn request(&self, request: AcceptedRequest) -> Result<String> {
        Ok(request.args.join("|"))
    }
    fn may_reconcile(&self) -> bool {
        let _ = self.asked.try_send(());
        false
    }
    fn reconcile(&self) -> Result<()> {
        panic!("reconciled without permission")
    }
    fn maintenance_ended(&self) {
        self.ended.send(()).unwrap();
    }
}

#[test]
fn a_daemon_waiting_to_build_answers_and_stops() {
    let (asked, asks) = mpsc::sync_channel(1);
    let (ended, ends) = mpsc::sync_channel(1);
    let served = Served::serve(
        AdmissionTier::Root,
        true,
        WIDE,
        QueuedDaemon { asked, ended },
    );
    asks.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(served.ask(&["status"]).unwrap().as_deref(), Some("status"));
    asks.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    served.stop().unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    ends.try_recv().expect("told that maintenance ended");
}
