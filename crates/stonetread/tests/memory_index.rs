use stonetread::{
    TokenCounter,
    memory::{MemoryIndex, MemoryRecord as Note},
};

#[test]
fn revisions_are_scoped_and_revocation_does_not_reveal_a_fallback() -> stonetread::Result<()> {
    let rows = [
        Note::new("a", "hours", 8, "source-8", "afternoon"),
        Note::new("b", "hours", 1, "source-b", "private"),
        Note::new("a", "hours", 7, "source-7", "morning"),
        Note::new("a", "fee", 2, "source-2", "old price"),
        Note::withdrawn("a", "fee", 3, "source-3"),
    ];
    let index = MemoryIndex::new(rows.into_iter().chain(rows))?;
    let count = TokenCounter::default();
    let mut visits = Vec::new();
    let denied = index.recall(["a"], 5, 100, &count, |r| {
        visits.push((r.source(), r.revision()));
        None
    });
    assert_eq!(denied.entries(), []);
    assert_eq!(visits, [("source-8", 8)]);
    let got = index.recall(["a", "a"], 5, 100, &count, |_| Some(1));
    assert_eq!(got.json(), r#"["afternoon"]"#);
    assert_eq!(got.entries()[0].text(), Some("afternoon"));
    assert_eq!(got.entries()[0].scope(), "a");
    let b = index.recall(["b"], 5, 100, &count, |_| Some(1));
    assert_eq!(b.json(), r#"["private"]"#);
    assert!(!format!("{index:?}{b:?}{:?}", b.entries()).contains("private"));
    assert!(!format!("{:?}", b.entries()).contains("source-b"));
    Ok(())
}

#[test]
fn rejects_conflicts_in_any_order_without_printing_records() {
    let a = Note::new("team", "limit", 2, "s", "not-for-debug");
    let newer = Note::new("team", "limit", 3, "next", "new");
    let other = Note::withdrawn("team", "limit", 2, "s");
    for rows in [[a, newer, other], [newer, other, a], [a, other, newer]] {
        let error = MemoryIndex::new(rows).unwrap_err();
        assert!(!error.to_string().contains("not-for-debug"));
    }
    for item in [
        Note::new("", "key", 0, "ref", "x"),
        Note::new("s", " ", 0, "ref", "x"),
        Note::new("s", "key", 0, "ref", "\n"),
        Note::withdrawn("s", "key", 0, ""),
    ] {
        assert!(MemoryIndex::new([item]).is_err());
    }
}

#[test]
fn checks_the_complete_escaped_payload_and_skips_a_large_note() -> stonetread::Result<()> {
    let huge = "가".repeat(2000);
    let small = "30 \"cm\"\n송부";
    let index = MemoryIndex::new([
        Note::new("a", "x", 1, "old", "one"),
        Note::new("a", "x", 2, "current", &huge),
        Note::new("a", "y", 1, "small", small),
        Note::new("a", "z", 1, "other", "extra"),
    ])?;
    let cost = TokenCounter::default();
    let raw = serde_json::json!([small]).to_string();
    let cap = cost.count(&raw);
    let plan = index.recall(["a"], 2, cap, &cost, |_| Some(1));
    assert_eq!(plan.json(), raw);
    assert_eq!(plan.tokens(), cap);
    assert_eq!(plan.entries().len(), 1);
    let shorter = index.recall(["a"], 2, cap - 1, &cost, |row| {
        (row.key() != "z").then_some(1)
    });
    assert_eq!(shorter.json(), "");
    assert_eq!(shorter.tokens(), 0);
    Ok(())
}

#[test]
fn empty_allowlist_and_zero_budgets_never_call_rank() -> stonetread::Result<()> {
    let index = MemoryIndex::new([Note::new("a", "x", 1, "s", "one")])?;
    for (scopes, limit, budget) in [(vec![], 1, 1), (vec!["a"], 0, 50), (vec!["a"], 10, 0)] {
        assert_eq!(
            index
                .recall(
                    scopes,
                    limit,
                    budget,
                    &TokenCounter::default(),
                    |_| unreachable!()
                )
                .entries(),
            []
        );
    }
    Ok(())
}

#[test]
fn score_then_key_are_independent_of_input_order() -> stonetread::Result<()> {
    let rows = [
        Note::new("a", "b", 2, "s", "B"),
        Note::new("a", "a", 8, "s", "A"),
        Note::new("b", "c", 1, "s", "C"),
    ];
    for items in [rows, [rows[1], rows[2], rows[0]]] {
        let index = MemoryIndex::new(items)?;
        let plan = index.recall(["b", "a"], 2, 1024, &TokenCounter::default(), |r| {
            Some(u64::from(r.key() == "c"))
        });
        assert_eq!(plan.json(), r#"["C","A"]"#);
    }
    Ok(())
}
