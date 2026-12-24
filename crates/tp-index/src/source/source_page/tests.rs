use super::*;
use crate::{search::InvocationDirectory, source::acquisition, store::Store};
use std::time::{Duration, Instant};

fn lines_page(body: &str, target: &str, limit: usize) -> Result<String> {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    std::fs::write(root.path().join("big.rs"), body).unwrap();
    let store = Store::unpublished(root.path(), cache.path())?;
    let origin = InvocationDirectory::root();
    let source = acquisition::acquire_current_path_without_cache(&store, target, None, &origin)?;
    let budget = OutputBudget::new(limit)?.with_format(OutputFormat::Lines);
    let text = render_owned(source, &budget, &json!({}))?;
    assert!(budget.fits(&text));
    Ok(text)
}

#[test]
fn the_budget_alone_bounds_rows_and_the_page_names_the_next_range() {
    let body = "let value = 1;\n".repeat(900);
    let all = lines_page(&body, "path:big.rs:1-600", 20_000).unwrap();
    assert!(all.starts_with("big.rs lines 1-600\n"));
    assert!(!all.contains("next: "));

    let page = lines_page(&body, "path:big.rs:101-600", 1_000).unwrap();
    let header = page.lines().next().unwrap();
    let shown: usize = header.rsplit('-').next().unwrap().parse().unwrap();
    assert!(shown > 101 && shown < 600, "{header}");
    assert!(
        page.contains(&format!("\nnext: show path:big.rs:{}-600\n", shown + 1)),
        "{page}"
    );
    // One more row would not have fit, so the page is not needlessly short.
    let more = lines_page(&body, &format!("path:big.rs:101-{}", shown + 8), 1_000).unwrap();
    assert!(more.contains("next: "), "{more}");
}

#[test]
fn candidate_rows_stay_within_the_budget_on_huge_input() {
    let many = b"x\n".repeat(1_000_000);
    assert_eq!(candidate_rows(&many, 0, 1, 500).len(), 500);
    let wide = [vec![b'a'; 5_000_000], b"\nshort\n".to_vec()].concat();
    assert!(candidate_rows(&wide, 0, 1, 2_500).is_empty());
    let rows = candidate_rows(&b"0123456789abcdef\n".repeat(100_000), 7, 1, 1_000);
    let held: usize = rows
        .iter()
        .map(|row| row["text"].as_str().unwrap().len())
        .sum();
    assert!(held <= 1_000 * PAGE_BYTES_PER_TOKEN);
    assert_eq!(rows[0]["start"], 7);
}

/// The `show` target a page's footer or a refusal tells the reader to run next.
fn printed_target(text: &str) -> Option<String> {
    let footer = text
        .lines()
        .find_map(|line| line.strip_prefix("next: show "));
    let advice = text
        .split_once("continue after it with `show ")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(target, _)| target);
    footer.or(advice).map(str::to_owned)
}

#[test]
fn printed_commands_lead_past_a_huge_line_to_the_end() {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    let normal = "fn small() {}\n".repeat(5);
    let body = format!("{normal}{}\n{normal}", "x".repeat(200_000));
    std::fs::write(root.path().join("mixed.rs"), body).unwrap();
    let store = Store::open(root.path(), cache.path()).unwrap();
    let origin = InvocationDirectory::root();
    let path_read = "path:mixed.rs".to_owned();
    let handle = acquisition::acquire(&store, &path_read, None, &origin)
        .unwrap()
        .handle;
    for (start, verified) in [(path_read, "current file"), (handle, "true")] {
        let mut target = start.clone();
        let mut pages = Vec::new();
        let mut refusals = 0;
        for _ in 0..6 {
            let budget = OutputBudget::new(600)
                .unwrap()
                .with_format(OutputFormat::Lines);
            let source = acquisition::acquire(&store, &target, None, &origin).unwrap();
            let text = match render_owned(source, &budget, &json!({})) {
                Ok(page) => {
                    assert!(page.contains(&format!("verified: {verified}\n")), "{page}");
                    pages.push(page.lines().next().unwrap().to_owned());
                    page
                }
                Err(error) => {
                    refusals += 1;
                    let message = error.to_string();
                    assert!(
                        message.contains("line 6 of `mixed.rs` is 200001 bytes"),
                        "{message}"
                    );
                    message
                }
            };
            match printed_target(&text) {
                Some(next) => target = next,
                None => break,
            }
        }
        assert_eq!(
            pages,
            ["mixed.rs lines 1-5", "mixed.rs lines 7-11"],
            "from {start}"
        );
        assert_eq!(refusals, 1);
    }
    let only = lines_page(&"y".repeat(200_000), "path:big.rs", 600).unwrap_err();
    assert!(only.to_string().ends_with("and ends this read"), "{only}");
}

#[test]
fn a_huge_file_and_a_huge_line_answer_quickly_within_budget() {
    let started = Instant::now();
    let page = lines_page(&"fn f() {}\n".repeat(1_000_000), "path:big.rs", 2_500).unwrap();
    assert!(page.len() < 2_500 * PAGE_BYTES_PER_TOKEN);
    let error = lines_page(&"a".repeat(8_000_000), "path:big.rs", 2_500).unwrap_err();
    assert!(
        error.to_string().starts_with("budget_too_small:"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
}
