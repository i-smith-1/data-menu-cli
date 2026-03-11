use std::fs;
use std::path::{Path, PathBuf};

use calamine::{Reader, Xlsx, open_workbook};
use polars::lazy::dsl::{col, len, lit};
use polars::prelude::*;
use rust_xlsxwriter::Workbook;

use crate::errors::{AppError, AppResult};

#[derive(Clone, Debug)]
pub enum FileFormat {
    Csv,
    Tsv,
    Json,
    Xlsx,
}

impl FileFormat {
    pub fn from_path(path: &Path) -> AppResult<Self> {
        let ext = path
            .extension()
            .and_then(|v| v.to_str())
            .map(|v| v.to_ascii_lowercase())
            .ok_or_else(|| AppError::UnsupportedFormat(path.display().to_string()))?;

        match ext.as_str() {
            "csv" => Ok(Self::Csv),
            "tsv" => Ok(Self::Tsv),
            "json" | "jsonl" | "ndjson" => Ok(Self::Json),
            "xlsx" => Ok(Self::Xlsx),
            _ => Err(AppError::UnsupportedFormat(path.display().to_string())),
        }
    }

    pub fn all() -> [Self; 4] {
        [Self::Csv, Self::Tsv, Self::Json, Self::Xlsx]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Xlsx => "xlsx",
        }
    }
}

#[derive(Clone, Debug)]
pub enum HeaderFormat {
    Snake,
    Kebab,
    Title,
    Lower,
    Upper,
    Trim,
}

impl HeaderFormat {
    pub fn all() -> [Self; 6] {
        [
            Self::Snake,
            Self::Kebab,
            Self::Title,
            Self::Lower,
            Self::Upper,
            Self::Trim,
        ]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Snake => "snake",
            Self::Kebab => "kebab",
            Self::Title => "title",
            Self::Lower => "lower",
            Self::Upper => "upper",
            Self::Trim => "trim",
        }
    }
}

#[derive(Clone, Debug)]
pub enum SimpleFormula {
    Constant(String),
    CopyColumn(String),
    Concat(Vec<String>),
}

impl SimpleFormula {
    pub fn parse(input: &str) -> AppResult<Self> {
        let trimmed = input.trim();
        if let Some(rest) = trimmed.strip_prefix("const:") {
            return Ok(Self::Constant(rest.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("copy:") {
            let col_name = rest.trim();
            if col_name.is_empty() {
                return Err(AppError::InvalidInput(
                    "copy formula requires a column name".to_string(),
                ));
            }
            return Ok(Self::CopyColumn(col_name.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("concat:") {
            let cols: Vec<String> = rest
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            if cols.is_empty() {
                return Err(AppError::InvalidInput(
                    "concat formula requires one or more columns".to_string(),
                ));
            }
            return Ok(Self::Concat(cols));
        }

        Err(AppError::InvalidInput(
            "formula must start with const:, copy:, or concat:".to_string(),
        ))
    }
}

#[derive(Clone, Debug)]
enum Transform {
    Rename {
        old: String,
        new: String,
    },
    Drop {
        name: String,
    },
    Add {
        name: String,
        formula: SimpleFormula,
    },
}

#[derive(Clone, Debug)]
pub struct DatasetSummary {
    pub source_path: PathBuf,
    pub source_format: FileFormat,
    pub row_count: usize,
    pub col_count: usize,
    pub columns: Vec<(String, String)>,
    pub dirty: bool,
}

#[derive(Clone)]
pub struct Dataset {
    source_path: PathBuf,
    source_format: FileFormat,
    base_lazy: LazyFrame,
    transforms: Vec<Transform>,
    dirty: bool,
}

impl Dataset {
    pub fn open(path: &Path) -> AppResult<Self> {
        let canonical = fs::canonicalize(path)?;
        let format = FileFormat::from_path(&canonical)?;
        let lazy = build_base_lazy(&canonical, &format)?;
        Ok(Self {
            source_path: canonical,
            source_format: format,
            base_lazy: lazy,
            transforms: Vec::new(),
            dirty: false,
        })
    }

    pub fn summary(&self) -> AppResult<DatasetSummary> {
        let lf = self.current_lazy();
        let schema = lf.clone().collect_schema()?;
        let cols = schema
            .iter_fields()
            .map(|field| (field.name().to_string(), field.dtype().to_string()))
            .collect::<Vec<_>>();

        let count_df = lf
            .select([len().cast(DataType::UInt64).alias("rows")])
            .collect()?;
        let row_count = count_df.column("rows")?.u64()?.get(0).unwrap_or_default() as usize;

        Ok(DatasetSummary {
            source_path: self.source_path.clone(),
            source_format: self.source_format.clone(),
            row_count,
            col_count: cols.len(),
            columns: cols,
            dirty: self.dirty,
        })
    }

    pub fn preview(&self, n: usize) -> AppResult<(DataFrame, DataFrame)> {
        let frame = self.current_lazy();
        let head = frame.clone().limit(n as u32).collect()?;
        let tail = frame.tail(n as u32).collect()?;
        Ok((head, tail))
    }

    pub fn columns(&self) -> AppResult<Vec<String>> {
        Ok(self
            .current_lazy()
            .collect_schema()?
            .iter_names()
            .map(|n| n.to_string())
            .collect())
    }

    pub fn rename_column(&mut self, old: &str, new: &str) -> AppResult<()> {
        validate_column_name(new)?;
        self.transforms.push(Transform::Rename {
            old: old.to_string(),
            new: new.to_string(),
        });
        self.validate_pipeline()?;
        self.dirty = true;
        Ok(())
    }

    pub fn drop_column(&mut self, name: &str) -> AppResult<()> {
        self.transforms.push(Transform::Drop { name: name.into() });
        self.validate_pipeline()?;
        self.dirty = true;
        Ok(())
    }

    pub fn add_column(&mut self, name: &str, formula: SimpleFormula) -> AppResult<()> {
        validate_column_name(name)?;
        self.transforms.push(Transform::Add {
            name: name.to_string(),
            formula,
        });
        self.validate_pipeline()?;
        self.dirty = true;
        Ok(())
    }

    pub fn format_headers(&mut self, mode: HeaderFormat) -> AppResult<()> {
        let current = self.columns()?;
        for old in current {
            let updated = normalize_header(&old, &mode);
            self.transforms
                .push(Transform::Rename { old, new: updated });
        }
        self.validate_pipeline()?;
        self.dirty = true;
        Ok(())
    }

    pub fn save_as(&self, path: &Path, format: FileFormat) -> AppResult<()> {
        let absolute_output = absolutize_path(path)?;
        if absolute_output == self.source_path {
            return Err(AppError::InvalidInput(
                "Save As cannot overwrite the original source file".to_string(),
            ));
        }

        let parent = path.parent().ok_or_else(|| {
            AppError::InvalidInput("output path must include a parent directory".to_string())
        })?;

        if !parent.exists() {
            return Err(AppError::InvalidInput(
                "output parent directory does not exist".to_string(),
            ));
        }
        if path.exists() {
            return Err(AppError::InvalidInput(
                "output file already exists; choose a new path".to_string(),
            ));
        }

        let mut frame = self.current_lazy().collect()?;
        match format {
            FileFormat::Csv => {
                let mut file = fs::File::create(path)?;
                CsvWriter::new(&mut file)
                    .include_header(true)
                    .finish(&mut frame)?;
            }
            FileFormat::Tsv => {
                let mut file = fs::File::create(path)?;
                CsvWriter::new(&mut file)
                    .with_separator(b'\t')
                    .include_header(true)
                    .finish(&mut frame)?;
            }
            FileFormat::Json => {
                let mut file = fs::File::create(path)?;
                JsonWriter::new(&mut file)
                    .with_json_format(JsonFormat::Json)
                    .finish(&mut frame)?;
            }
            FileFormat::Xlsx => {
                write_xlsx(path, &frame)?;
            }
        }

        Ok(())
    }

    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    fn validate_pipeline(&self) -> AppResult<()> {
        let _ = self.current_lazy().collect_schema()?;
        Ok(())
    }

    fn current_lazy(&self) -> LazyFrame {
        let mut lf = self.base_lazy.clone();
        for transform in &self.transforms {
            lf = apply_transform(lf, transform);
        }
        lf
    }
}

fn build_base_lazy(path: &Path, format: &FileFormat) -> AppResult<LazyFrame> {
    let lf = match format {
        FileFormat::Csv => LazyCsvReader::new(path).with_low_memory(true).finish()?,
        FileFormat::Tsv => LazyCsvReader::new(path)
            .with_separator(b'\t')
            .with_low_memory(true)
            .finish()?,
        FileFormat::Json => LazyJsonLineReader::new(path).low_memory(true).finish()?,
        FileFormat::Xlsx => build_xlsx_lazy(path)?,
    };
    Ok(lf)
}

fn build_xlsx_lazy(path: &Path) -> AppResult<LazyFrame> {
    let mut workbook: Xlsx<_> = open_workbook(path)?;
    let first_sheet = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| AppError::InvalidInput("xlsx file has no sheets".to_string()))?;

    let range = workbook.worksheet_range(&first_sheet)?;
    let mut rows = range.rows();
    let header_row = rows
        .next()
        .ok_or_else(|| AppError::InvalidInput("xlsx sheet has no header row".to_string()))?;

    let headers = header_row
        .iter()
        .enumerate()
        .map(|(idx, cell)| {
            let value = cell.to_string();
            if value.trim().is_empty() {
                format!("column_{idx}")
            } else {
                value
            }
        })
        .collect::<Vec<_>>();

    let mut values = vec![Vec::<String>::new(); headers.len()];
    for row in rows {
        for (idx, col_values) in values.iter_mut().enumerate() {
            let value = row.get(idx).map(ToString::to_string).unwrap_or_default();
            col_values.push(value);
        }
    }

    let columns = headers
        .iter()
        .zip(values)
        .map(|(header, vals)| Series::new(header.as_str().into(), vals).into_column())
        .collect::<Vec<_>>();

    Ok(DataFrame::new(columns)?.lazy())
}

fn apply_transform(lf: LazyFrame, transform: &Transform) -> LazyFrame {
    match transform {
        Transform::Rename { old, new } => lf.rename([old.as_str()], [new.as_str()], true),
        Transform::Drop { name } => lf.drop([name.as_str()]),
        Transform::Add { name, formula } => {
            let expr = match formula {
                SimpleFormula::Constant(v) => lit(v.clone()),
                SimpleFormula::CopyColumn(source) => col(source),
                SimpleFormula::Concat(columns) => {
                    let mut exprs = columns.iter().map(col);
                    let first = exprs.next().unwrap_or_else(|| lit(""));
                    exprs.fold(first, |acc, next| acc + next)
                }
            };
            lf.with_column(expr.alias(name))
        }
    }
}

fn write_xlsx(path: &Path, frame: &DataFrame) -> AppResult<()> {
    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();

    let names = frame.get_column_names_str();
    for (col_idx, name) in names.iter().enumerate() {
        worksheet.write_string(0, col_idx as u16, *name)?;
    }

    for row_idx in 0..frame.height() {
        for (col_idx, name) in names.iter().enumerate() {
            let value = frame
                .column(name)
                .ok()
                .and_then(|s| s.get(row_idx).ok())
                .map(|v| v.to_string())
                .unwrap_or_default();
            worksheet.write_string((row_idx + 1) as u32, col_idx as u16, value)?;
        }
    }

    workbook.save(path)?;
    Ok(())
}

fn absolutize_path(path: &Path) -> AppResult<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

fn validate_column_name(name: &str) -> AppResult<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "column name cannot be empty".to_string(),
        ));
    }
    if trimmed.len() > 128 {
        return Err(AppError::InvalidInput(
            "column name must be 128 characters or fewer".to_string(),
        ));
    }
    Ok(())
}

fn normalize_header(input: &str, mode: &HeaderFormat) -> String {
    let trimmed = input.trim();
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(current.clone());
            current.clear();
        }
    }
    if !current.is_empty() {
        words.push(current);
    }

    if words.is_empty() {
        return "column".to_string();
    }

    match mode {
        HeaderFormat::Snake => words
            .iter()
            .map(|w| w.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join("_"),
        HeaderFormat::Kebab => words
            .iter()
            .map(|w| w.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join("-"),
        HeaderFormat::Title => words
            .iter()
            .map(|w| {
                let mut chars = w.chars();
                match chars.next() {
                    Some(first) => format!(
                        "{}{}",
                        first.to_ascii_uppercase(),
                        chars.as_str().to_ascii_lowercase()
                    ),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        HeaderFormat::Lower => trimmed.to_ascii_lowercase(),
        HeaderFormat::Upper => trimmed.to_ascii_uppercase(),
        HeaderFormat::Trim => trimmed.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{HeaderFormat, SimpleFormula, normalize_header};

    #[test]
    fn parses_formula_types() {
        assert!(matches!(
            SimpleFormula::parse("const:hello").expect("const formula should parse"),
            SimpleFormula::Constant(_)
        ));
        assert!(matches!(
            SimpleFormula::parse("copy:name").expect("copy formula should parse"),
            SimpleFormula::CopyColumn(_)
        ));
        assert!(matches!(
            SimpleFormula::parse("concat:first,last").expect("concat formula should parse"),
            SimpleFormula::Concat(_)
        ));
    }

    #[test]
    fn normalizes_headers() {
        assert_eq!(
            normalize_header("First Name", &HeaderFormat::Snake),
            "first_name"
        );
        assert_eq!(
            normalize_header("total-cost", &HeaderFormat::Title),
            "Total Cost"
        );
    }
}
