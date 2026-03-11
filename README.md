# data-menu-cli

Menu-driven Rust TUI for large-file data analysis and light transformation.

## Features

- Arrow-key navigation for all menus (`Up/Down/Left/Right`) with `Enter` to select.
- File explorer for opening `csv`, `tsv`, `json/jsonl/ndjson`, and `xlsx` files.
- Data summary with row count, column count, and inferred schema.
- Live `head` and `tail` panes that refresh after each edit.
- Common formatting actions:
  - rename column
  - drop column (multi-step confirmation)
  - add column with simple formulas
  - format headers (`snake`, `kebab`, `title`, `lower`, `upper`, `trim`)
- Save As only (never overwrites original path).
- Save As uses an in-app file browser plus a filename input box.
- Multi-step confirmation for Save As.
- `q` closes the app safely (with confirmation when there are unsaved changes).

## Simple formulas

When adding a column, enter one of the following:

- `const:<value>`
- `copy:<column_name>`
- `concat:<col1>,<col2>,...`

## Run

```bash
cargo run
```

## Notes on large files

- CSV/TSV/JSON use Polars lazy readers with low-memory settings.
- Operations are represented as a lazy transform pipeline and validated before commit.
- Preview panes collect only small windows (`head` and `tail`) to reduce UI-time memory pressure.
- Save As currently materializes the transformed frame at write time.

## Controls

- `Up/Down`: move selection
- `Right` or `Enter`: select/confirm
- `Left`: parent/back in file browsers
- `b`: universal back (except while typing in input boxes)
- `q`: safe quit (except while typing in input boxes)
- `Esc`: cancel modal
- Typing is only required in input dialogs (new names, formulas, file names).
