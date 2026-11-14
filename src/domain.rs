use std::fmt;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    Io(String),
    CommandFailed { code: i32, message: String },
    Cancelled(String),
    InvalidInput(String),
    Gateway(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Io(msg) => write!(f, "IO error: {msg}"),
            AppError::CommandFailed { code, message } => {
                if message.is_empty() {
                    write!(f, "Command failed with exit code {code}")
                } else {
                    write!(f, "Command failed ({code}): {message}")
                }
            }
            AppError::Cancelled(msg) => write!(f, "{msg}"),
            AppError::InvalidInput(msg) => write!(f, "{msg}"),
            AppError::Gateway(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        AppError::Io(err.to_string())
    }
}

impl From<String> for AppError {
    fn from(msg: String) -> Self {
        AppError::Gateway(msg)
    }
}

impl From<&str> for AppError {
    fn from(msg: &str) -> Self {
        AppError::Gateway(msg.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub name: String,
    pub accelerator: String,
    pub machine_shape: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size_display: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenInfo {
    pub exists: bool,
    pub account: Option<String>,
    pub expiry: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareChoice {
    Cpu,
    GpuT4,
    GpuL4,
    GpuA100,
    GpuH100,
    TpuV5e1,
    TpuV6e1,
}

impl HardwareChoice {
    pub fn from_choice_index(idx: &str) -> Option<Self> {
        match idx.trim() {
            "1" => Some(Self::Cpu),
            "2" => Some(Self::GpuT4),
            "3" => Some(Self::GpuL4),
            "4" => Some(Self::GpuA100),
            "5" => Some(Self::GpuH100),
            "6" => Some(Self::TpuV5e1),
            "7" => Some(Self::TpuV6e1),
            _ => None,
        }
    }

    pub fn cli_args(&self) -> &'static [&'static str] {
        match self {
            Self::Cpu => &[],
            Self::GpuT4 => &["--gpu", "T4"],
            Self::GpuL4 => &["--gpu", "L4"],
            Self::GpuA100 => &["--gpu", "A100"],
            Self::GpuH100 => &["--gpu", "H100"],
            Self::TpuV5e1 => &["--tpu", "v5e1"],
            Self::TpuV6e1 => &["--tpu", "v6e1"],
        }
    }

    pub fn supports_high_mem(&self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::GpuT4 | Self::GpuA100 | Self::GpuH100
        )
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::GpuT4 => "GPU T4",
            Self::GpuL4 => "GPU L4",
            Self::GpuA100 => "GPU A100",
            Self::GpuH100 => "GPU H100",
            Self::TpuV5e1 => "TPU v5e1",
            Self::TpuV6e1 => "TPU v6e1",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionConfig {
    pub name: Option<String>,
    pub hardware: HardwareChoice,
    pub high_mem: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLevel {
    Ok,
    Warn,
    Err,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBanner {
    pub level: StatusLevel,
    pub message: String,
}

impl StatusBanner {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            level: StatusLevel::Ok,
            message: message.into(),
        }
    }

    pub fn warn(message: impl Into<String>) -> Self {
        Self {
            level: StatusLevel::Warn,
            message: message.into(),
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            level: StatusLevel::Err,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuNav {
    Continue,
    Back,
    MainMenu,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItemKind {
    Action,
    Separator,
    GroupHeader,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub shortcut: Option<char>,
    pub label: String,
    pub description: Option<String>,
    pub kind: MenuItemKind,
    pub disabled: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            shortcut: None,
            label: label.into(),
            description: None,
            kind: MenuItemKind::Action,
            disabled: false,
        }
    }

    pub fn with_shortcut(shortcut: char, label: impl Into<String>) -> Self {
        Self {
            shortcut: Some(shortcut),
            label: label.into(),
            description: None,
            kind: MenuItemKind::Action,
            disabled: false,
        }
    }

    pub fn separator() -> Self {
        Self {
            shortcut: None,
            label: String::new(),
            description: None,
            kind: MenuItemKind::Separator,
            disabled: true,
        }
    }

    pub fn group(label: impl Into<String>) -> Self {
        Self {
            shortcut: None,
            label: label.into(),
            description: None,
            kind: MenuItemKind::GroupHeader,
            disabled: true,
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn shortcut(mut self, shortcut: char) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn is_selectable(&self) -> bool {
        matches!(self.kind, MenuItemKind::Action) && !self.disabled
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSpec {
    pub title: String,
    pub breadcrumb: Option<String>,
    pub status_pill: Option<String>,
    pub banner: Option<StatusBanner>,
    pub items: Vec<MenuItem>,
    pub footer_hint: Option<String>,
    pub columns: u8,
}

impl MenuSpec {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            breadcrumb: None,
            status_pill: None,
            banner: None,
            items: Vec::new(),
            footer_hint: None,
            columns: 1,
        }
    }

    pub fn breadcrumb(mut self, breadcrumb: impl Into<String>) -> Self {
        self.breadcrumb = Some(breadcrumb.into());
        self
    }

    pub fn status_pill(mut self, pill: impl Into<String>) -> Self {
        self.status_pill = Some(pill.into());
        self
    }

    pub fn banner(mut self, banner: Option<StatusBanner>) -> Self {
        self.banner = banner;
        self
    }

    pub fn items(mut self, items: Vec<MenuItem>) -> Self {
        self.items = items;
        self
    }

    pub fn footer_hint(mut self, hint: impl Into<String>) -> Self {
        self.footer_hint = Some(hint.into());
        self
    }

    pub fn columns(mut self, columns: u8) -> Self {
        self.columns = columns.clamp(1, 2);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuSelection {
    Selected(usize),
    Shortcut(char),
    Back,
    Eof,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    Line(String),
    Interrupted,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status_code == 0
    }

    pub fn combined_output(&self) -> String {
        match (self.stdout.trim().is_empty(), self.stderr.trim().is_empty()) {
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout.trim_end(), self.stderr.trim_end()),
            (true, true) => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPlan {
    Direct {
        size_bytes: u64,
        size_mb: u64,
    },
    Chunked {
        size_bytes: u64,
        size_mb: u64,
        chunk_size_bytes: usize,
    },
}

impl TransferPlan {
    pub const THRESHOLD_MB: u64 = 50;
    pub const DEFAULT_CHUNK_SIZE_BYTES: usize = 40 * 1024 * 1024;

    pub fn for_size(size_bytes: u64) -> Self {
        let size_mb = size_bytes / 1024 / 1024;
        if size_mb < Self::THRESHOLD_MB {
            Self::Direct {
                size_bytes,
                size_mb,
            }
        } else {
            Self::Chunked {
                size_bytes,
                size_mb,
                chunk_size_bytes: Self::DEFAULT_CHUNK_SIZE_BYTES,
            }
        }
    }
}
