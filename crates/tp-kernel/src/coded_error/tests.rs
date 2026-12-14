use super::*;

#[test]
fn every_code_parses_from_its_own_spelling() {
    for &code in ErrorCode::ALL {
        assert_eq!(ErrorCode::parse(code.as_str()), Some(code));
        assert_eq!(code.to_string(), code.as_str());
    }
    let mut spellings = ErrorCode::ALL
        .iter()
        .map(|code| code.as_str())
        .collect::<Vec<_>>();
    spellings.sort_unstable();
    spellings.dedup();
    assert_eq!(spellings.len(), ErrorCode::ALL.len(), "codes are unique");
}

#[test]
fn raised_codes_render_exactly_code_colon_message() {
    let path = "src/lib.rs";
    let error = coded!(StaleSource, "{path} changed; search again");
    assert_eq!(
        error.to_string(),
        "stale_source: src/lib.rs changed; search again"
    );
    assert_eq!(format_chain(&error), error.to_string());
    assert_eq!(error.error_code(), Some(ErrorCode::StaleSource));
    assert_eq!(error.message(), "src/lib.rs changed; search again");
}

#[test]
fn every_code_renders_as_the_text_it_replaced() {
    for &code in ErrorCode::ALL {
        let cause = || std::io::Error::other("cause");
        let text = format!("{code}: detail {}", 7);
        let raised = CodedError::new(code, format!("detail {}", 7));
        assert_eq!(raised.to_string(), text);
        let coded = Err::<(), _>(cause())
            .with_coded_context(|| CodedError::new(code, "detail 7"))
            .unwrap_err();
        assert_eq!(format_chain(&coded), format!("{text}: cause"), "{code}");
        assert_eq!(coded.to_string(), text, "{code}");
        assert_eq!(
            CodedError::from_relayed(format!("daemon: {}", format_chain(&raised)))
                .map(|relayed| relayed.code()),
            Ok(code),
            "relayed {code}"
        );
    }
}

#[test]
fn coded_context_preserves_cause_chain_and_codes() {
    let io = || std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
    let coded = Err::<(), _>(io())
        .with_coded_context(|| coded!(SourceUnavailable, "path missing or unsafe"))
        .unwrap_err();
    assert_eq!(
        format_chain(&coded),
        "source_unavailable: path missing or unsafe: gone"
    );
    assert!(ErrorCode::SourceUnavailable.matches(&coded));
    assert!(
        std::error::Error::source(&coded)
            .is_some_and(|cause| cause.downcast_ref::<std::io::Error>().is_some())
    );

    let missing = None::<()>
        .with_coded_context(|| coded!(Usage, "show TARGET"))
        .unwrap_err();
    assert_eq!(format_chain(&missing), "usage: show TARGET");
}

#[derive(Debug)]
struct HelpfulWrapper(CodedError);

impl fmt::Display for HelpfulWrapper {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}; try again", self.0)
    }
}

impl std::error::Error for HelpfulWrapper {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn codes_stay_visible_through_wrapping_errors() {
    let inner = Err::<(), _>(std::io::Error::other("denied"))
        .with_coded_context(|| coded!(SourceUnavailable, "path missing or unsafe"))
        .unwrap_err();
    let wrapped = HelpfulWrapper(inner);
    assert_eq!(
        coded_error_in(&wrapped).map(CodedError::code),
        Some(ErrorCode::SourceUnavailable)
    );
}

#[test]
fn the_outermost_code_wins_and_inner_stays_discoverable() {
    let inner = crate::kernel_error::KernelError::from(coded!(StaleSource, "changed"));
    let outer = inner.wrap_coded(|| coded!(TimedOut, "query deadline expired"));
    assert_eq!(outer.error_code(), Some(ErrorCode::TimedOut));
    assert!(outer.has_code_anywhere(ErrorCode::StaleSource));
    assert_eq!(
        format_chain(&outer),
        "timed_out: query deadline expired: stale_source: changed"
    );
}

#[test]
fn details_and_appended_text_keep_the_code() {
    let missing = coded!(SourceUnavailable, "path missing or unsafe")
        .with_detail(CodeDetail::PathMissingOrUnsafe)
        .caused_by(std::io::Error::other("gone"));
    let hinted = missing.appended("; present in parent index");
    assert_eq!(
        hinted.to_string(),
        "source_unavailable: path missing or unsafe; present in parent index"
    );
    assert_eq!(
        format_chain(&hinted),
        hinted.to_string(),
        "appended drops the source"
    );
    assert_eq!(hinted.error_detail(), Some(CodeDetail::PathMissingOrUnsafe));
}

#[test]
fn relayed_text_is_parsed_once_and_kept_verbatim() {
    let relayed = CodedError::from_relayed("daemon: daemon: daemon_busy:  pool=query".into())
        .expect("relayed code");
    assert_eq!(relayed.code(), ErrorCode::DaemonBusy);
    assert!(relayed.is_relay_wrapped());
    assert_eq!(
        relayed.to_string(),
        "daemon: daemon: daemon_busy:  pool=query"
    );
    assert_eq!(relayed.message(), "pool=query");

    let direct = CodedError::from_relayed("timed_out: phase=connecting".into()).unwrap();
    assert!(!direct.is_relay_wrapped());
    let wrapped = direct.relayed_by_daemon();
    assert_eq!(wrapped.to_string(), "daemon: timed_out: phase=connecting");
    assert_eq!(wrapped.message(), "phase=connecting");

    let locked = CodedError::from_relayed("database is locked".into()).unwrap();
    assert_eq!(locked.code(), ErrorCode::DatabaseLocked);

    for text in [
        "load page: timed_out: x",
        "daemon response exceeds 4 MiB",
        "invalid_colour: x",
    ] {
        assert_eq!(
            CodedError::from_relayed(text.into()).unwrap_err(),
            text.to_owned()
        );
    }
}
