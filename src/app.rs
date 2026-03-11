use std::fs;
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use polars::prelude::DataFrame;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Terminal;

use crate::data::{Dataset, FileFormat, HeaderFormat, SimpleFormula};
use crate::errors::{AppError, AppResult};

const ACTIONS: [&str; 7] = [
    "Summary",
    "Rename Column",
    "Drop Column",
    "Add Column",
    "Format Headers",
    "Save As",
    "Close File",
];

pub fn run() -> AppResult<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_app(&mut terminal);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

fn run_app(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> AppResult<()> {
    let mut app = App::new()?;

    loop {
        terminal.draw(|f| app.draw(f))?;

        if event::poll(Duration::from_millis(200))? {
            let evt = event::read()?;
            if let Event::Key(key) = evt {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if let Err(err) = app.handle_key(key.code) {
                    app.status = format!("Operation failed: {err}");
                    app.modal = Modal::Message(err.to_string());
                }
                if app.should_quit {
                    break;
                }
            }
        }
    }

    Ok(())
}

#[derive(Clone)]
struct FileEntry {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

enum Screen {
    Home,
    Explorer,
    Workspace,
}

enum Modal {
    None,
    Message(String),
    Pick {
        title: String,
        items: Vec<String>,
        selected: usize,
        purpose: PickPurpose,
    },
    Input {
        title: String,
        hint: String,
        buffer: String,
        purpose: InputPurpose,
    },
    Confirm {
        title: String,
        detail: String,
        step: usize,
        required_steps: usize,
        purpose: ConfirmPurpose,
    },
    SaveAsBrowser {
        format: FileFormat,
        current_dir: PathBuf,
        items: Vec<FileEntry>,
        selected: usize,
        file_name: String,
    },
}

#[derive(Clone)]
enum PickPurpose {
    RenameColumn,
    DropColumn,
    HeaderFormat,
    SaveFormat,
}

#[derive(Clone)]
enum InputPurpose {
    RenameNewName { old: String },
    AddColumnName,
    AddColumnFormula { new_name: String },
}

#[derive(Clone)]
enum ConfirmPurpose {
    DropColumn { name: String },
    SaveAs { path: PathBuf, format: FileFormat },
    Quit,
}

struct App {
    should_quit: bool,
    screen: Screen,
    home_selected: usize,
    explorer_dir: PathBuf,
    explorer_items: Vec<FileEntry>,
    explorer_selected: usize,
    workspace_selected: usize,
    dataset: Option<Dataset>,
    status: String,
    summary_lines: Vec<String>,
    head_lines: Vec<String>,
    tail_lines: Vec<String>,
    modal: Modal,
}

impl App {
    fn new() -> AppResult<Self> {
        let explorer_dir = std::env::current_dir()?;
        let mut app = Self {
            should_quit: false,
            screen: Screen::Home,
            home_selected: 0,
            explorer_dir,
            explorer_items: Vec::new(),
            explorer_selected: 0,
            workspace_selected: 0,
            dataset: None,
            status: "Ready".to_string(),
            summary_lines: vec!["No file loaded".to_string()],
            head_lines: vec![],
            tail_lines: vec![],
            modal: Modal::None,
        };
        app.reload_explorer()?;
        Ok(app)
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        if matches!(self.modal, Modal::SaveAsBrowser { .. }) {
            self.draw_save_as_screen(f);
            return;
        }

        match self.screen {
            Screen::Home => self.draw_home(f),
            Screen::Explorer => self.draw_explorer(f),
            Screen::Workspace => self.draw_workspace(f),
        }
        self.draw_modal(f);
    }

    fn handle_key(&mut self, code: KeyCode) -> AppResult<()> {
        if self.is_typing_modal() {
            return self.handle_modal_key(code);
        }

        if matches!(code, KeyCode::Char('q') | KeyCode::Char('Q')) {
            return self.handle_quit();
        }

        if matches!(code, KeyCode::Char('b') | KeyCode::Char('B')) {
            return self.handle_back();
        }

        if !matches!(self.modal, Modal::None) {
            return self.handle_modal_key(code);
        }

        match self.screen {
            Screen::Home => self.handle_home_key(code),
            Screen::Explorer => self.handle_explorer_key(code),
            Screen::Workspace => self.handle_workspace_key(code),
        }
    }

    fn is_typing_modal(&self) -> bool {
        matches!(
            self.modal,
            Modal::Input { .. } | Modal::SaveAsBrowser { .. }
        )
    }

    fn handle_quit(&mut self) -> AppResult<()> {
        let has_unsaved = self.dataset.as_ref().map(|d| d.dirty()).unwrap_or(false);
        if has_unsaved {
            self.modal = Modal::Confirm {
                title: "Confirm Quit".to_string(),
                detail: "Unsaved changes detected. Step 1/2: press Right once, then Enter to quit safely"
                    .to_string(),
                step: 0,
                required_steps: 1,
                purpose: ConfirmPurpose::Quit,
            };
            return Ok(());
        }

        self.should_quit = true;
        Ok(())
    }

    fn handle_back(&mut self) -> AppResult<()> {
        if !matches!(self.modal, Modal::None) {
            self.modal = Modal::None;
            return Ok(());
        }

        match self.screen {
            Screen::Home => {}
            Screen::Explorer | Screen::Workspace => self.screen = Screen::Home,
        }
        Ok(())
    }

    fn handle_home_key(&mut self, code: KeyCode) -> AppResult<()> {
        let max = 3usize;
        match code {
            KeyCode::Up => {
                if self.home_selected > 0 {
                    self.home_selected -= 1;
                }
            }
            KeyCode::Down => {
                if self.home_selected < max {
                    self.home_selected += 1;
                }
            }
            KeyCode::Enter => match self.home_selected {
                0 => self.screen = Screen::Explorer,
                1 => {
                    self.modal = Modal::Message("Recent files are not implemented yet".to_string());
                }
                2 => {
                    self.modal = Modal::Message(
                        "Arrow keys navigate. Enter selects. b goes back. q quits safely. Typing appears only in required input dialogs.".to_string(),
                    )
                }
                3 => self.should_quit = true,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    fn handle_explorer_key(&mut self, code: KeyCode) -> AppResult<()> {
        match code {
            KeyCode::Up => {
                if self.explorer_selected > 0 {
                    self.explorer_selected -= 1;
                }
            }
            KeyCode::Down => {
                if self.explorer_selected + 1 < self.explorer_items.len() {
                    self.explorer_selected += 1;
                }
            }
            KeyCode::Left => {
                if let Some(parent) = self.explorer_dir.parent() {
                    self.explorer_dir = parent.to_path_buf();
                    self.reload_explorer()?;
                }
            }
            KeyCode::Enter | KeyCode::Right => {
                if let Some(selected) = self.explorer_items.get(self.explorer_selected).cloned() {
                    if selected.is_dir {
                        self.explorer_dir = selected.path;
                        self.reload_explorer()?;
                    } else {
                        self.open_dataset(selected.path.as_path())?;
                        self.screen = Screen::Workspace;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_workspace_key(&mut self, code: KeyCode) -> AppResult<()> {
        match code {
            KeyCode::Up => {
                if self.workspace_selected > 0 {
                    self.workspace_selected -= 1;
                }
            }
            KeyCode::Down => {
                if self.workspace_selected + 1 < ACTIONS.len() {
                    self.workspace_selected += 1;
                }
            }
            KeyCode::Esc => self.screen = Screen::Home,
            KeyCode::Enter | KeyCode::Right => self.execute_workspace_action()?,
            _ => {}
        }
        Ok(())
    }

    fn handle_modal_key(&mut self, code: KeyCode) -> AppResult<()> {
        let mut pick_to_resolve: Option<(PickPurpose, String)> = None;
        let mut input_to_resolve: Option<(InputPurpose, String)> = None;
        let mut confirm_to_resolve: Option<ConfirmPurpose> = None;
        let mut pending_save_as: Option<(PathBuf, FileFormat)> = None;
        let mut next_modal: Option<Modal> = None;

        match &mut self.modal {
            Modal::Message(_) => {
                if matches!(
                    code,
                    KeyCode::Enter | KeyCode::Esc | KeyCode::Left | KeyCode::Right
                ) {
                    self.modal = Modal::None;
                }
            }
            Modal::Pick {
                items,
                selected,
                purpose,
                ..
            } => match code {
                KeyCode::Up => {
                    if *selected > 0 {
                        *selected -= 1;
                    }
                }
                KeyCode::Down => {
                    if *selected + 1 < items.len() {
                        *selected += 1;
                    }
                }
                KeyCode::Esc | KeyCode::Left => self.modal = Modal::None,
                KeyCode::Enter | KeyCode::Right => {
                    let choice = items.get(*selected).cloned().unwrap_or_default();
                    pick_to_resolve = Some((purpose.clone(), choice));
                }
                _ => {}
            },
            Modal::Input {
                buffer, purpose, ..
            } => match code {
                KeyCode::Esc | KeyCode::Left => self.modal = Modal::None,
                KeyCode::Backspace => {
                    buffer.pop();
                }
                KeyCode::Enter => {
                    let value = buffer.trim().to_string();
                    input_to_resolve = Some((purpose.clone(), value));
                }
                KeyCode::Char(ch) => {
                    if buffer.len() < 512 {
                        buffer.push(ch);
                    }
                }
                _ => {}
            },
            Modal::Confirm {
                step,
                required_steps,
                purpose,
                ..
            } => match code {
                KeyCode::Esc | KeyCode::Left => self.modal = Modal::None,
                KeyCode::Right => {
                    if *step < *required_steps {
                        *step += 1;
                    }
                }
                KeyCode::Enter => {
                    if *step >= *required_steps {
                        confirm_to_resolve = Some(purpose.clone());
                    }
                }
                _ => {}
            },
            Modal::SaveAsBrowser {
                format,
                current_dir,
                items,
                selected,
                file_name,
            } => match code {
                KeyCode::Up => {
                    if *selected > 0 {
                        *selected -= 1;
                    }
                }
                KeyCode::Down => {
                    if *selected + 1 < items.len() {
                        *selected += 1;
                    }
                }
                KeyCode::Left => {
                    if let Some(parent) = current_dir.parent() {
                        *current_dir = parent.to_path_buf();
                        *items = explorer_items_for(current_dir)?;
                        *selected = 0;
                    }
                }
                KeyCode::Right => {
                    if let Some(entry) = items.get(*selected).cloned() {
                        if entry.is_dir {
                            *current_dir = entry.path;
                            *items = explorer_items_for(current_dir)?;
                            *selected = 0;
                        } else {
                            *file_name = entry.name;
                        }
                    }
                }
                KeyCode::Esc => next_modal = Some(Modal::None),
                KeyCode::Backspace => {
                    file_name.pop();
                }
                KeyCode::Enter => {
                    let trimmed = file_name.trim();
                    if trimmed.is_empty() {
                        next_modal = Some(Modal::Message("File name cannot be empty".to_string()));
                    } else {
                        let output_name = with_format_extension(trimmed, format);
                        pending_save_as = Some((current_dir.join(output_name), format.clone()));
                    }
                }
                KeyCode::Char(ch) => {
                    if file_name.len() < 255 {
                        file_name.push(ch);
                    }
                }
                _ => {}
            },
            Modal::None => {}
        }

        if let Some((purpose, choice)) = pick_to_resolve {
            self.resolve_pick(&purpose, &choice)?;
        }
        if let Some((purpose, value)) = input_to_resolve {
            self.resolve_input(&purpose, value)?;
        }
        if let Some(purpose) = confirm_to_resolve {
            self.resolve_confirm(&purpose)?;
        }
        if let Some((path, format)) = pending_save_as {
            let ds = self.dataset.as_ref().ok_or(AppError::NoDataset)?;
            if path == ds.source_path() {
                self.modal =
                    Modal::Message("Save As cannot overwrite original file path".to_string());
            } else {
                self.modal = Modal::Confirm {
                    title: "Confirm Save As".to_string(),
                    detail: "Step 1/2: press Right twice, then Enter to finalize Save As"
                        .to_string(),
                    step: 0,
                    required_steps: 2,
                    purpose: ConfirmPurpose::SaveAs { path, format },
                };
            }
        } else if let Some(modal) = next_modal {
            self.modal = modal;
        }

        Ok(())
    }

    fn execute_workspace_action(&mut self) -> AppResult<()> {
        self.ensure_dataset()?;

        match self.workspace_selected {
            0 => self.refresh_preview()?,
            1 => {
                let cols = self
                    .dataset
                    .as_ref()
                    .ok_or(AppError::NoDataset)?
                    .columns()?;
                self.modal = Modal::Pick {
                    title: "Select column to rename".to_string(),
                    items: cols,
                    selected: 0,
                    purpose: PickPurpose::RenameColumn,
                };
            }
            2 => {
                let cols = self
                    .dataset
                    .as_ref()
                    .ok_or(AppError::NoDataset)?
                    .columns()?;
                self.modal = Modal::Pick {
                    title: "Select column to drop".to_string(),
                    items: cols,
                    selected: 0,
                    purpose: PickPurpose::DropColumn,
                };
            }
            3 => {
                self.modal = Modal::Input {
                    title: "Add column".to_string(),
                    hint: "Type a new column name".to_string(),
                    buffer: String::new(),
                    purpose: InputPurpose::AddColumnName,
                };
            }
            4 => {
                let items = HeaderFormat::all()
                    .iter()
                    .map(|h| h.as_str().to_string())
                    .collect::<Vec<_>>();
                self.modal = Modal::Pick {
                    title: "Select header format".to_string(),
                    items,
                    selected: 0,
                    purpose: PickPurpose::HeaderFormat,
                };
            }
            5 => {
                let items = FileFormat::all()
                    .iter()
                    .map(|f| f.as_str().to_string())
                    .collect::<Vec<_>>();
                self.modal = Modal::Pick {
                    title: "Select output format".to_string(),
                    items,
                    selected: 0,
                    purpose: PickPurpose::SaveFormat,
                };
            }
            6 => {
                self.dataset = None;
                self.summary_lines = vec!["No file loaded".to_string()];
                self.head_lines.clear();
                self.tail_lines.clear();
                self.screen = Screen::Home;
            }
            _ => {}
        }
        Ok(())
    }

    fn resolve_pick(&mut self, purpose: &PickPurpose, choice: &str) -> AppResult<()> {
        match purpose {
            PickPurpose::RenameColumn => {
                self.modal = Modal::Input {
                    title: "Rename column".to_string(),
                    hint: format!("Type new name for {choice}"),
                    buffer: String::new(),
                    purpose: InputPurpose::RenameNewName {
                        old: choice.to_string(),
                    },
                };
            }
            PickPurpose::DropColumn => {
                self.modal = Modal::Confirm {
                    title: "Confirm drop column".to_string(),
                    detail: format!(
                        "Step 1/2: press Right once, then Enter to drop column '{choice}'."
                    ),
                    step: 0,
                    required_steps: 1,
                    purpose: ConfirmPurpose::DropColumn {
                        name: choice.to_string(),
                    },
                };
            }
            PickPurpose::HeaderFormat => {
                let mode = HeaderFormat::all()
                    .into_iter()
                    .find(|x| x.as_str() == choice)
                    .ok_or_else(|| AppError::InvalidInput("invalid header format".to_string()))?;

                let ds = self.dataset.as_mut().ok_or(AppError::NoDataset)?;
                ds.format_headers(mode)?;
                self.refresh_preview()?;
                self.modal = Modal::None;
            }
            PickPurpose::SaveFormat => {
                let format = FileFormat::all()
                    .into_iter()
                    .find(|x| x.as_str() == choice)
                    .ok_or_else(|| AppError::InvalidInput("invalid output format".to_string()))?;
                let ds = self.dataset.as_ref().ok_or(AppError::NoDataset)?;
                let start_dir = ds
                    .source_path()
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    });
                self.modal = Modal::SaveAsBrowser {
                    format,
                    current_dir: start_dir.clone(),
                    items: explorer_items_for(&start_dir)?,
                    selected: 0,
                    file_name: String::new(),
                };
            }
        }

        Ok(())
    }

    fn resolve_input(&mut self, purpose: &InputPurpose, value: String) -> AppResult<()> {
        if value.is_empty() {
            self.modal = Modal::Message("Input cannot be empty".to_string());
            return Ok(());
        }

        match purpose {
            InputPurpose::RenameNewName { old } => {
                let ds = self.dataset.as_mut().ok_or(AppError::NoDataset)?;
                ds.rename_column(old, &value)?;
                self.refresh_preview()?;
                self.modal = Modal::None;
            }
            InputPurpose::AddColumnName => {
                self.modal = Modal::Input {
                    title: "Add column formula".to_string(),
                    hint: "Use const:value | copy:column | concat:col1,col2".to_string(),
                    buffer: String::new(),
                    purpose: InputPurpose::AddColumnFormula { new_name: value },
                };
            }
            InputPurpose::AddColumnFormula { new_name } => {
                let formula = SimpleFormula::parse(&value)?;
                let ds = self.dataset.as_mut().ok_or(AppError::NoDataset)?;
                ds.add_column(new_name, formula)?;
                self.refresh_preview()?;
                self.modal = Modal::None;
            }
        }
        Ok(())
    }

    fn resolve_confirm(&mut self, purpose: &ConfirmPurpose) -> AppResult<()> {
        match purpose {
            ConfirmPurpose::DropColumn { name } => {
                let ds = self.dataset.as_mut().ok_or(AppError::NoDataset)?;
                ds.drop_column(name)?;
                self.refresh_preview()?;
                self.modal = Modal::None;
            }
            ConfirmPurpose::SaveAs { path, format } => {
                let ds = self.dataset.as_ref().ok_or(AppError::NoDataset)?;
                ds.save_as(path, format.clone())?;
                self.status = format!("Saved as {}", path.display());
                self.modal = Modal::None;
            }
            ConfirmPurpose::Quit => {
                self.should_quit = true;
                self.modal = Modal::None;
            }
        }
        Ok(())
    }

    fn ensure_dataset(&self) -> AppResult<()> {
        if self.dataset.is_none() {
            return Err(AppError::NoDataset);
        }
        Ok(())
    }

    fn reload_explorer(&mut self) -> AppResult<()> {
        self.explorer_items = explorer_items_for(&self.explorer_dir)?;
        self.explorer_selected = 0;

        Ok(())
    }

    fn open_dataset(&mut self, path: &Path) -> AppResult<()> {
        let dataset = Dataset::open(path)?;
        self.dataset = Some(dataset);
        self.status = format!("Loaded {}", path.display());
        self.refresh_preview()
    }

    fn refresh_preview(&mut self) -> AppResult<()> {
        let dataset = self.dataset.as_ref().ok_or(AppError::NoDataset)?;
        let summary = dataset.summary()?;
        let (head, tail) = dataset.preview(5)?;

        self.summary_lines = vec![
            format!("Path: {}", summary.source_path.display()),
            format!("Format: {}", summary.source_format.as_str()),
            format!("Rows: {}", summary.row_count),
            format!("Columns: {}", summary.col_count),
            format!("Dirty: {}", summary.dirty),
            "Schema:".to_string(),
        ];
        for (name, dtype) in summary.columns.iter().take(12) {
            self.summary_lines.push(format!("- {name}: {dtype}"));
        }

        self.head_lines = dataframe_lines(&head, 8);
        self.tail_lines = dataframe_lines(&tail, 8);
        Ok(())
    }

    fn draw_home(&self, f: &mut ratatui::Frame) {
        let items = ["Open File", "Recent Files", "Help", "Exit"]
            .iter()
            .map(|x| ListItem::new(*x))
            .collect::<Vec<_>>();

        let mut state = ListState::default();
        state.select(Some(self.home_selected));

        let list = List::new(items)
            .block(
                Block::default()
                    .title("Data Menu CLI")
                    .borders(Borders::ALL),
            )
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(8), Constraint::Min(0)])
            .split(f.area());

        f.render_stateful_widget(list, chunks[0], &mut state);
        let status = Paragraph::new(self.status.as_str())
            .block(Block::default().title("Status").borders(Borders::ALL));
        f.render_widget(status, chunks[1]);
    }

    fn draw_explorer(&self, f: &mut ratatui::Frame) {
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(0), Constraint::Length(3)])
            .split(f.area());

        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(root[0]);

        let items = self
            .explorer_items
            .iter()
            .map(|entry| {
                let label = if entry.is_dir {
                    format!("[D] {}", entry.name)
                } else {
                    format!("[F] {}", entry.name)
                };
                ListItem::new(label)
            })
            .collect::<Vec<_>>();

        let mut state = ListState::default();
        state.select(Some(self.explorer_selected));
        let list = List::new(items)
            .block(
                Block::default()
                    .title(format!("File Explorer: {}", self.explorer_dir.display()))
                    .borders(Borders::ALL),
            )
            .highlight_style(
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            );
        f.render_stateful_widget(list, chunks[0], &mut state);

        let details = self
            .explorer_items
            .get(self.explorer_selected)
            .map(|item| {
                if item.is_dir {
                    format!("Directory\n{}", item.path.display())
                } else {
                    let size = fs::metadata(&item.path)
                        .map(|m| m.len())
                        .unwrap_or_default();
                    format!("File\n{}\n{} bytes", item.path.display(), size)
                }
            })
            .unwrap_or_else(|| "No entries".to_string());

        let detail_widget = Paragraph::new(details)
            .block(Block::default().title("Details").borders(Borders::ALL))
            .wrap(Wrap { trim: true });
        f.render_widget(detail_widget, chunks[1]);

        let hint = Paragraph::new(
            "Explorer controls: Up/Down move | Left parent directory | Right open/select | b back | q safe quit",
        )
        .block(Block::default().title("Controls").borders(Borders::ALL));
        f.render_widget(hint, root[1]);
    }

    fn draw_workspace(&self, f: &mut ratatui::Frame) {
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(3),
            ])
            .split(f.area());

        let status_bar = Paragraph::new(self.status.as_str())
            .block(Block::default().title("Status").borders(Borders::ALL));
        f.render_widget(status_bar, root[0]);

        let content = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(26), Constraint::Min(0)])
            .split(root[1]);

        let action_items = ACTIONS
            .iter()
            .map(|x| ListItem::new(*x))
            .collect::<Vec<_>>();
        let mut action_state = ListState::default();
        action_state.select(Some(self.workspace_selected));
        let action_list = List::new(action_items)
            .block(Block::default().title("Actions").borders(Borders::ALL))
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            );
        f.render_stateful_widget(action_list, content[0], &mut action_state);

        let preview = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Percentage(33),
                Constraint::Percentage(33),
            ])
            .split(content[1]);

        let summary = Paragraph::new(self.summary_lines.join("\n"))
            .block(Block::default().title("Summary").borders(Borders::ALL))
            .wrap(Wrap { trim: true });
        f.render_widget(summary, preview[0]);

        let head = Paragraph::new(self.head_lines.join("\n"))
            .block(Block::default().title("Head").borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        f.render_widget(head, preview[1]);

        let tail = Paragraph::new(self.tail_lines.join("\n"))
            .block(Block::default().title("Tail").borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        f.render_widget(tail, preview[2]);

        let hint = Paragraph::new(
            "Use arrow keys to navigate. Enter/Right selects. Left/Esc cancel. b back. q safe quit. Input dialogs allow typing.",
        )
        .block(Block::default().title("Controls").borders(Borders::ALL));
        f.render_widget(hint, root[2]);
    }

    fn draw_save_as_screen(&self, f: &mut ratatui::Frame) {
        let Modal::SaveAsBrowser {
            format,
            current_dir,
            items,
            selected,
            file_name,
        } = &self.modal
        else {
            return;
        };

        let area = f.area();
        f.render_widget(Clear, area);
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(3),
                Constraint::Length(3),
            ])
            .split(area);

        let title = Paragraph::new(format!(
            "Save As ({}) - {}",
            format.as_str(),
            current_dir.display()
        ))
        .block(
            Block::default()
                .title("Save As Browser")
                .borders(Borders::ALL),
        );
        f.render_widget(title, root[0]);

        let mut state = ListState::default();
        state.select(Some(*selected));
        let list_items = items
            .iter()
            .map(|entry| {
                if entry.is_dir {
                    ListItem::new(format!("[D] {}", entry.name))
                } else {
                    ListItem::new(format!("[F] {}", entry.name))
                }
            })
            .collect::<Vec<_>>();
        let list = List::new(list_items)
            .block(Block::default().title("Files").borders(Borders::ALL))
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
        f.render_stateful_widget(list, root[1], &mut state);

        let file_input = Paragraph::new(format!(
            "> {}  (.{} will be used)",
            file_name,
            format.as_str()
        ))
        .block(Block::default().title("File name").borders(Borders::ALL));
        f.render_widget(file_input, root[2]);

        let help = Paragraph::new(
            "Up/Down: navigate | Left: parent | Right: open dir/select file name | Type: name | Enter: continue save | Esc: cancel",
        )
        .block(Block::default().title("Controls").borders(Borders::ALL));
        f.render_widget(help, root[3]);
    }

    fn draw_modal(&self, f: &mut ratatui::Frame) {
        match &self.modal {
            Modal::None => {}
            Modal::Message(text) => {
                self.render_popup(f, "Message", text);
            }
            Modal::Pick {
                title,
                items,
                selected,
                ..
            } => {
                let area = centered_rect(60, 65, f.area());
                f.render_widget(Clear, area);
                let mut state = ListState::default();
                state.select(Some(*selected));
                let widget = List::new(
                    items
                        .iter()
                        .map(|x| ListItem::new(x.as_str()))
                        .collect::<Vec<_>>(),
                )
                .block(Block::default().title(title.as_str()).borders(Borders::ALL))
                .highlight_style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                );
                f.render_stateful_widget(widget, area, &mut state);
            }
            Modal::Input {
                title,
                hint,
                buffer,
                ..
            } => {
                self.render_popup(
                    f,
                    title,
                    &format!("{hint}\n\n> {buffer}\n\nEnter submits, Esc cancels"),
                );
            }
            Modal::Confirm {
                title,
                detail,
                step,
                required_steps,
                ..
            } => {
                self.render_popup(
                    f,
                    title,
                    &format!(
                        "{detail}\n\nProgress: {step}/{required_steps}\nRight advances confirmation stage. Enter confirms at final stage."
                    ),
                );
            }
            Modal::SaveAsBrowser { .. } => {}
        }
    }

    fn render_popup(&self, f: &mut ratatui::Frame, title: &str, body: &str) {
        let area = centered_rect(65, 45, f.area());
        f.render_widget(Clear, area);
        let popup = Paragraph::new(body)
            .block(Block::default().title(title).borders(Borders::ALL))
            .wrap(Wrap { trim: true });
        f.render_widget(popup, area);
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn with_format_extension(name: &str, format: &FileFormat) -> String {
    let mut path = PathBuf::from(name.trim());
    path.set_extension(format.as_str());
    path.to_string_lossy().to_string()
}

fn is_supported_data_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "xlsx"
            )
        })
        .unwrap_or(false)
}

fn explorer_items_for(dir: &Path) -> AppResult<Vec<FileEntry>> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            dirs.push(FileEntry {
                name,
                path,
                is_dir: true,
            });
        } else if is_supported_data_file(&path) {
            files.push(FileEntry {
                name,
                path,
                is_dir: false,
            });
        }
    }

    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    files.sort_by(|a, b| a.name.cmp(&b.name));
    dirs.extend(files);
    Ok(dirs)
}

fn dataframe_lines(df: &DataFrame, max_columns: usize) -> Vec<String> {
    if df.width() == 0 {
        return vec!["(no columns)".to_string()];
    }

    let col_names = df
        .get_column_names_str()
        .into_iter()
        .take(max_columns)
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();

    let mut lines = vec![col_names.join(" | ")];
    for row_idx in 0..df.height() {
        let mut cells = Vec::new();
        for col_name in &col_names {
            let value = df
                .column(col_name)
                .ok()
                .and_then(|s| s.get(row_idx).ok())
                .map(|av| av.to_string())
                .unwrap_or_default();
            let clipped = if value.len() > 36 {
                format!("{}...", &value[..33])
            } else {
                value
            };
            cells.push(clipped);
        }
        lines.push(cells.join(" | "));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::with_format_extension;
    use crate::data::FileFormat;

    #[test]
    fn appends_expected_extension() {
        assert_eq!(
            with_format_extension("export", &FileFormat::Csv),
            "export.csv"
        );
    }

    #[test]
    fn replaces_extension_for_selected_format() {
        assert_eq!(
            with_format_extension("export.tsv", &FileFormat::Json),
            "export.json"
        );
    }
}
