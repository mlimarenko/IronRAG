//! Full historical schema fixtures share the oldest dump as their base; later
//! revisions are materialized byte-for-byte from zero-context line deltas.
//!
//! A delta file contains hunk headers `@@ <start> <remove> <insert>` where
//! `<start>` is the number of base lines before the hunk, followed by `<remove>`
//! lines prefixed `-` and `<insert>` lines prefixed `+`.

use std::sync::OnceLock;

const ADMISSION_VISIBILITY_POLICY_SQL: &str =
    include_str!("../../fixtures/schema/admission_visibility_policy.sql");
const VISION_RECOGNITION_DELTA: &str =
    include_str!("../../fixtures/schema/vision_recognition.delta");
const XBERG_RECOGNITION_DELTA: &str = include_str!("../../fixtures/schema/xberg_recognition.delta");

pub(crate) fn admission_visibility_policy_sql() -> &'static str {
    ADMISSION_VISIBILITY_POLICY_SQL
}

pub(crate) fn vision_recognition_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| apply_line_delta(ADMISSION_VISIBILITY_POLICY_SQL, VISION_RECOGNITION_DELTA))
}

pub(crate) fn xberg_recognition_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| apply_line_delta(vision_recognition_sql(), XBERG_RECOGNITION_DELTA))
}

fn apply_line_delta(base: &str, delta: &str) -> String {
    let mut source = base.split_inclusive('\n').enumerate().peekable();
    let mut lines = delta.split_inclusive('\n');
    let mut sql = String::with_capacity(base.len());
    while let Some(header) = lines.next() {
        let mut fields = header.split_whitespace();
        assert_eq!(fields.next(), Some("@@"));
        let [start, remove, insert] = std::array::from_fn(|_| {
            fields
                .next()
                .expect("missing delta field")
                .parse::<usize>()
                .expect("invalid delta field")
        });
        assert!(fields.next().is_none());
        while source.peek().is_some_and(|(index, _)| *index < start) {
            sql.push_str(source.next().expect("peeked source line").1);
        }
        for _ in 0..remove {
            let removed =
                lines.next().and_then(|line| line.strip_prefix('-')).expect("missing removal");
            assert_eq!(source.next().expect("missing source line").1, removed);
        }
        for _ in 0..insert {
            sql.push_str(
                lines.next().and_then(|line| line.strip_prefix('+')).expect("missing insertion"),
            );
        }
    }
    sql.extend(source.map(|(_, line)| line));
    sql
}
