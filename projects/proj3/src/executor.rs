use crate::metastore::Metastore;
use crate::models::{
    LogicalColumnType, MultipleProblemsError, MultipleProblemsErrorProblemsInner,
    QueryResultInner, QueryResultInnerColumnsInner, TableSchema,
};
use crate::planner::{CopyPlan, Plan, SelectPlan};
use crate::queries::QueryResult;

use proj2::batch::{BATCH_SIZE, Batch, Column, ColumnType};
use proj2::file::{FileReader, FileWriter};

use std::path::Path;

pub async fn execute(
    plan: Plan,
    metastore: &Metastore,
) -> Result<Option<QueryResult>, MultipleProblemsError> {
    match plan {
        Plan::Copy(copy) => execute_copy(copy, metastore).await.map(|_| None),
        Plan::Select(select) => execute_select(select).await.map(Some),
    }
}

async fn execute_copy(plan: CopyPlan, metastore: &Metastore) -> Result<(), MultipleProblemsError> {
    let new_file = metastore.new_pending_file();
    let new_path = new_file.path().to_path_buf();
    let schema = plan.schema.clone();
    let csv_path = plan.csv_path.clone();
    let has_header = plan.has_header;
    let mapping = plan.column_mapping.clone();

    tokio::task::spawn_blocking(move || {
        write_table_file(&new_path, &schema, &csv_path, has_header, &mapping)
    })
    .await
    .map_err(|e| MultipleProblemsError {
        problems: vec![MultipleProblemsErrorProblemsInner {
            error: format!("COPY task failed: {e}"),
            context: None,
        }],
    })?
    .map_err(|e| MultipleProblemsError {
        problems: vec![MultipleProblemsErrorProblemsInner {
            error: e,
            context: None,
        }],
    })?;

    metastore
        .commit_copy(&plan.table_id, new_file)
        .await
        .map_err(|e| MultipleProblemsError {
            problems: vec![MultipleProblemsErrorProblemsInner {
                error: e,
                context: None,
            }],
        })
}

fn write_table_file(
    new_path: &Path,
    schema: &TableSchema,
    csv_path: &Path,
    has_header: bool,
    mapping: &[usize],
) -> Result<(), String> {
    let column_types = schema
        .columns
        .iter()
        .map(|c| match c.r#type {
            LogicalColumnType::Int64 => ColumnType::Int,
            LogicalColumnType::Varchar => ColumnType::Varchar,
        })
        .collect();

    let new_path = new_path
        .to_str()
        .ok_or_else(|| format!("Path {} is not valid UTF-8", new_path.display()))?;
    let mut writer = FileWriter::new(new_path, column_types)
        .map_err(|e| format!("Cannot create table file: {e}"))?;

    let mut csv_reader = csv::ReaderBuilder::new()
        .has_headers(has_header)
        .from_path(csv_path)
        .map_err(|e| format!("Cannot open CSV file: {e}"))?;

    let mut builder = BatchBuilder::new(schema);
    for (row_idx, record) in csv_reader.records().enumerate() {
        let line = row_idx + 1 + usize::from(has_header);
        let record = record.map_err(|e| format!("CSV line {line}: {e}"))?;

        if record.len() < mapping.len() {
            return Err(format!(
                "CSV line {line}: expected at least {} columns, found {}",
                mapping.len(),
                record.len()
            ));
        }
        for (csv_col, &table_col) in mapping.iter().enumerate() {
            builder
                .push(table_col, &record[csv_col])
                .map_err(|e| format!("CSV line {line}, column {}: {e}", csv_col + 1))?;
        }
        builder.row_count += 1;

        if builder.row_count == BATCH_SIZE as usize {
            writer
                .write_batch(&builder.into_batch()?)
                .map_err(|e| format!("Cannot write table file: {e}"))?;
            builder = BatchBuilder::new(schema);
        }
    }
    
    if builder.row_count > 0 {
        writer
            .write_batch(&builder.into_batch()?)
            .map_err(|e| format!("Cannot write table file: {e}"))?;
    }

    writer.flush().map_err(|e| format!("Cannot write table file: {e}"))
}

struct BatchBuilder {
    columns: Vec<ColumnBuilder>,
    row_count: usize,
}

enum ColumnBuilder {
    Int(Vec<i64>),
    Varchar { offsets: Vec<u32>, data: Vec<u8> },
}

impl BatchBuilder {
    fn new(schema: &TableSchema) -> Self {
        let columns = schema
            .columns
            .iter()
            .map(|c| match c.r#type {
                LogicalColumnType::Int64 => ColumnBuilder::Int(Vec::new()),
                LogicalColumnType::Varchar => ColumnBuilder::Varchar {
                    offsets: vec![0],
                    data: Vec::new(),
                },
            })
            .collect();
        Self { columns, row_count: 0 }
    }

    fn push(&mut self, column: usize, value: &str) -> Result<(), String> {
        match &mut self.columns[column] {
            ColumnBuilder::Int(values) => {
                let v = value
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| format!("{value} is not a valid INT64"))?;
                values.push(v);
            }
            ColumnBuilder::Varchar { offsets, data } => {
                data.extend_from_slice(value.as_bytes());
                let end = u32::try_from(data.len())
                    .map_err(|_| "VARCHAR data in one batch is too large".to_string())?;
                offsets.push(end);
            }
        }
        Ok(())
    }

    fn into_batch(self) -> Result<Batch, String> {
        let columns = self
            .columns
            .into_iter()
            .map(|c| match c {
                ColumnBuilder::Int(values) => Column::IntColumn(values),
                ColumnBuilder::Varchar { offsets, data } => Column::VarcharColumn { offsets, data },
            })
            .collect();
        Batch::new(self.row_count as u16, columns)
    }
}

async fn execute_select(plan: SelectPlan) -> Result<QueryResult, MultipleProblemsError> {
    tokio::task::spawn_blocking(move || read_table(&plan))
        .await
        .map_err(|e| MultipleProblemsError {
            problems: vec![MultipleProblemsErrorProblemsInner {
                error: format!("SELECT failed: {e}"),
                context: None,
            }],
        })?
        .map_err(|e| MultipleProblemsError {
            problems: vec![MultipleProblemsErrorProblemsInner {
                error: e,
                context: None,
            }],
        })
}

fn read_table(plan: &SelectPlan) -> Result<QueryResult, String> {
    let mut columns: Vec<QueryResultInnerColumnsInner> = plan
        .schema
        .columns
        .iter()
        .map(|c| match c.r#type {
            LogicalColumnType::Int64 => QueryResultInnerColumnsInner::Int64Column(Vec::new()),
            LogicalColumnType::Varchar => QueryResultInnerColumnsInner::VarcharColumn(Vec::new()),
        })
        .collect();
    let limit = plan.limit.unwrap_or(usize::MAX);
    let mut row_count = 0;

    for file in &plan.files {
        if row_count >= limit {
            break;
        }
        let path = file
            .path()
            .to_str()
            .ok_or_else(|| format!("Path {} is not valid UTF-8", file.path().display()))?;
        let reader = FileReader::new(path)
            .map_err(|e| format!("Cannot open table file: {e}"))?;

        for batch in reader {
            if row_count >= limit {
                break;
            }
            let batch = batch.map_err(|e| format!("Cannot read table file: {e}"))?;
            let take = (batch.row_count as usize).min(limit - row_count);

            if batch.columns.len() != columns.len() {
                return Err("Table file does not match table schema".to_string());
            }

            for (out, column) in columns.iter_mut().zip(&batch.columns) {
                append_column(out, column, take)?;
            }
            row_count += take;
        }
    }

    Ok(vec![QueryResultInner {
        row_count: Some(row_count as i32),
        columns: Some(columns),
    }])
}

fn append_column(
    out: &mut QueryResultInnerColumnsInner,
    column: &Column,
    take: usize,
) -> Result<(), String> {
    match (out, column) {
        (QueryResultInnerColumnsInner::Int64Column(out), Column::IntColumn(values)) => {
            out.extend_from_slice(&values[..take]);
        }
        (QueryResultInnerColumnsInner::VarcharColumn(out), Column::VarcharColumn { offsets, data }) => {
            for i in 0..take {
                let bytes = &data[offsets[i] as usize..offsets[i + 1] as usize];
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| "Table file contains invalid UTF-8".to_string())?;
                out.push(text.to_string());
            }
        }
        _ => return Err("Table file does not match table schema".to_string()),
    }
    Ok(())
}
