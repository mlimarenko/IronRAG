use super::*;
use crate::shared::extraction::table_markdown::SemanticTableContext;
use crate::shared::extraction::table_summary::TableColumnSummary;

fn summary_chunks(label: &str, summaries: Vec<TableColumnSummary>) -> Vec<RuntimeMatchedChunk> {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    summaries
        .iter()
        .enumerate()
        .map(|(index, summary)| RuntimeMatchedChunk {
            chunk_id: Uuid::now_v7(),
            revision_id,
            chunk_index: index as i32,
            chunk_kind: Some("metadata_block".into()),
            document_id,
            document_label: label.into(),
            excerpt: String::new(),
            score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
            score: Some(10.0 - index as f32),
            source_text: render_table_column_summary(summary),
        })
        .collect()
}

#[test]
fn build_table_summary_grounded_answer_reports_most_frequent_values() {
    let summaries = build_table_column_summaries(
        SemanticTableContext { sheet_name: Some("organizations-100"), ..Default::default() },
        &["Country".to_string(), "Industry".to_string()],
        &[
            vec!["Sweden".to_string(), "Plastics".to_string()],
            vec!["Benin".to_string(), "Plastics".to_string()],
            vec!["Sweden".to_string(), "Printing".to_string()],
            vec!["Benin".to_string(), "Printing".to_string()],
        ],
    );
    let chunks = summary_chunks("organizations-100.csv", summaries);

    assert_eq!(
        build_table_summary_grounded_answer(
            "What is the most frequent Country in organizations-100.csv?",
            Some(&table_frequency_ir()),
            &chunks,
        ),
        Some(
            "The most frequent `Country` values are `Benin`, `Sweden` (`2` rows each).".to_string()
        )
    );
}

#[test]
fn build_table_summary_grounded_answer_reports_no_single_most_frequent_value() {
    let summaries = build_table_column_summaries(
        SemanticTableContext { sheet_name: Some("records-b"), ..Default::default() },
        &["City".to_string()],
        &[vec!["Moscow".to_string()], vec!["London".to_string()], vec!["Berlin".to_string()]],
    );
    let chunks = summary_chunks("records-b.csv", summaries);

    assert_eq!(
        build_table_summary_grounded_answer(
            "What is the most frequent City in records-b.csv?",
            Some(&table_frequency_ir()),
            &chunks,
        ),
        Some(
            "There is no single most frequent `City` value: every value appears once.".to_string()
        )
    );
}

#[test]
fn build_table_summary_grounded_answer_reports_average_values() {
    let summaries = build_table_column_summaries(
        SemanticTableContext { sheet_name: Some("products-100"), ..Default::default() },
        &["Stock".to_string()],
        &["100", "200", "200", "300", "N/A"].map(|value| vec![value.into()]),
    );
    let chunks = summary_chunks("products-100.csv", summaries);

    assert_eq!(
        build_table_summary_grounded_answer(
            "What is the average Stock in products-100.csv?",
            Some(&table_average_ir()),
            &chunks,
        ),
        Some("The average of numeric values in `Stock` is `200`.".to_string())
    );
}

#[test]
fn build_table_summary_grounded_answer_reports_average_number_of_employees() {
    let summaries = build_table_column_summaries(
        SemanticTableContext { sheet_name: Some("organizations-100"), ..Default::default() },
        &["Number of Employees".to_string()],
        &[vec!["10".to_string()], vec!["20".to_string()]],
    );
    let chunks = summary_chunks("organizations-100.csv", summaries);

    assert_eq!(
        build_table_summary_grounded_answer(
            "What is the average Number of Employees in organizations-100.csv?",
            Some(&table_average_ir()),
            &chunks,
        ),
        Some("The average of numeric values in `Number of Employees` is `15`.".to_string())
    );
}

#[test]
fn ranked_rows_cannot_supply_a_full_table_statistic_to_the_answer_or_prompt() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let chunks = (1..=4)
        .map(|value| RuntimeMatchedChunk {
            chunk_id: Uuid::now_v7(),
            revision_id,
            chunk_index: value,
            chunk_kind: Some("table_row".into()),
            document_id,
            document_label: "sample-heavy-1.xls".to_string(),
            excerpt: String::new(),
            score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
            score: Some(0.25),
            source_text: format!("Sheet: Sheet1 | Row {value} | Stock: {value} | City: London"),
        })
        .collect::<Vec<_>>();

    for (question, ir) in [
        ("What is the average Stock in sample-heavy-1.xls?", table_average_ir()),
        ("What is the most frequent City in sample-heavy-1.xls?", table_frequency_ir()),
    ] {
        assert!(build_table_summary_grounded_answer(question, Some(&ir), &chunks).is_none());
        assert!(render_table_summary_chunk_section(question, Some(&ir), &chunks).is_empty());
    }
}

#[test]
fn table_summary_requires_a_prepared_metadata_chunk_and_preserves_escaped_names() {
    let summary = |sheet, table| {
        build_table_column_summaries(
            SemanticTableContext {
                sheet_name: Some(sheet),
                table_name: Some(table),
                table_ref: None,
            },
            &["Stock".into()],
            &[vec!["1".into()], vec!["3".into()]],
        )
        .remove(0)
    };
    let mut chunks =
        summary_chunks("inventory.xls", vec![summary("A|B", "C"), summary("A", "B|C")]);
    let ir = table_average_ir();
    let render = |chunks: &[RuntimeMatchedChunk]| {
        render_table_summary_chunk_section("Average Stock", Some(&ir), chunks)
    };
    chunks[0].chunk_kind = Some("paragraph".into());
    assert!(render(&chunks[..1]).is_empty());
    chunks[0].chunk_kind = Some("metadata_block".into());
    let section = render(&chunks);
    assert_eq!(section.matches("Average: 2").count(), 2);
    assert!(section.contains(r"Sheet: A\|B | Table: C"));
    assert!(section.contains(r"Sheet: A | Table: B\|C"));
}

#[test]
fn frequency_prompt_keeps_the_value_at_the_end_of_a_long_summary() {
    let sheet = "Monthly inventory ".repeat(9);
    let rows = ["London", "Berlin", "London"].map(|city| vec![city.into()]);
    let summaries = build_table_column_summaries(
        SemanticTableContext { sheet_name: Some(&sheet), ..Default::default() },
        &["City".into()],
        &rows,
    );
    let chunks = summary_chunks("Inventory", summaries);
    assert!(chunks[0].source_text.chars().count() > 320);
    let section = render_table_summary_chunk_section(
        "Most frequent City",
        Some(&table_frequency_ir()),
        &chunks,
    );
    assert!(section.ends_with("Most Frequent Values: London"));
}
