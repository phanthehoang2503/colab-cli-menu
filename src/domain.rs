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
pub enum TokenExpiryStatus {
    Unknown,
    Valid,
    ExpiringSoon,
    Expired,
}

impl TokenInfo {
    /// Evaluates token expiry relative to `now_unix_secs` using pure-std UTC parsing.
    pub fn expiry_status(&self, now_unix_secs: u64) -> TokenExpiryStatus {
        const TWENTY_FOUR_HOURS_SECS: i128 = 24 * 3600;
        let Some(raw) = self.expiry.as_deref() else {
            return TokenExpiryStatus::Unknown;
        };
        let Some(expiry_secs) = parse_iso8601_utc_secs(raw) else {
            return TokenExpiryStatus::Unknown;
        };
        let expiry = expiry_secs as i128;
        let now = now_unix_secs as i128;
        if expiry <= now {
            TokenExpiryStatus::Expired
        } else if expiry - now <= TWENTY_FOUR_HOURS_SECS {
            TokenExpiryStatus::ExpiringSoon
        } else {
            TokenExpiryStatus::Valid
        }
    }
}

fn parse_digits(s: &str, expected_len: usize) -> Option<u32> {
    if s.len() != expected_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts a Gregorian `(year, month, day)` to days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_iso8601_utc_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_digits(&s[0..4], 4)? as i64;
    let month = parse_digits(&s[5..7], 2)?;
    let day = parse_digits(&s[8..10], 2)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return None;
    }

    let days = days_from_civil(year, month, day);
    if s.len() == 10 {
        return Some(days * 86_400);
    }

    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let rest = &s[11..];
    if rest.len() < 8 {
        return None;
    }
    let rbytes = rest.as_bytes();
    if rbytes[2] != b':' || rbytes[5] != b':' {
        return None;
    }
    let hour = parse_digits(&rest[0..2], 2)? as i64;
    let minute = parse_digits(&rest[3..5], 2)? as i64;
    let second = parse_digits(&rest[6..8], 2)? as i64;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut tz_part = &rest[8..];
    if let Some(after_dot) = tz_part.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 {
            return None;
        }
        tz_part = &after_dot[frac_len..];
    }

    let offset_secs: i64 = if tz_part.is_empty() || tz_part.eq_ignore_ascii_case("z") {
        0
    } else if tz_part.len() == 6
        && (tz_part.starts_with('+') || tz_part.starts_with('-'))
        && tz_part.as_bytes()[3] == b':'
    {
        let sign: i64 = if tz_part.starts_with('+') { 1 } else { -1 };
        let off_h = parse_digits(&tz_part[1..3], 2)? as i64;
        let off_m = parse_digits(&tz_part[4..6], 2)? as i64;
        if off_h > 23 || off_m > 59 {
            return None;
        }
        sign * (off_h * 3600 + off_m * 60)
    } else {
        return None;
    };

    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs)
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

    pub fn as_id(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::GpuT4 => "gpu_t4",
            Self::GpuL4 => "gpu_l4",
            Self::GpuA100 => "gpu_a100",
            Self::GpuH100 => "gpu_h100",
            Self::TpuV5e1 => "tpu_v5e1",
            Self::TpuV6e1 => "tpu_v6e1",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "cpu" => Some(Self::Cpu),
            "gpu_t4" => Some(Self::GpuT4),
            "gpu_l4" => Some(Self::GpuL4),
            "gpu_a100" => Some(Self::GpuA100),
            "gpu_h100" => Some(Self::GpuH100),
            "tpu_v5e1" => Some(Self::TpuV5e1),
            "tpu_v6e1" => Some(Self::TpuV6e1),
            _ => None,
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
    pub initial_selection: Option<usize>,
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
            initial_selection: None,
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

    pub fn initial_selection(mut self, idx: Option<usize>) -> Self {
        self.initial_selection = idx;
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

#[cfg(test)]
mod tests {
    use super::{days_from_civil, HardwareChoice, MenuSpec, TokenExpiryStatus, TokenInfo};

    fn token_with_expiry(expiry: Option<&str>) -> TokenInfo {
        TokenInfo {
            exists: true,
            account: Some("user@example.com".to_string()),
            expiry: expiry.map(str::to_string),
        }
    }

    #[test]
    fn menu_spec_initial_selection_defaults_to_none_and_sets_via_builder() {
        let default_spec = MenuSpec::new("Test");
        assert_eq!(default_spec.initial_selection, None);

        let with_sel = MenuSpec::new("Test").initial_selection(Some(3));
        assert_eq!(with_sel.initial_selection, Some(3));

        let cleared = with_sel.initial_selection(None);
        assert_eq!(cleared.initial_selection, None);
    }

    #[test]
    fn utc_epoch_math_matches_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(days_from_civil(2024, 3, 1), 19_783);
    }

    #[test]
    fn token_expiry_status_missing_or_unparseable_is_unknown() {
        let now = 1_700_000_000;
        assert_eq!(
            token_with_expiry(None).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("not-a-date")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("2026-02-29T00:00:00Z")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("2026-13-01")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("2026-01-01T24:00:00Z")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
        assert_eq!(
            token_with_expiry(Some("2026-01-01T12:00:00+99:00")).expiry_status(now),
            TokenExpiryStatus::Unknown
        );
    }

    #[test]
    fn token_expiry_status_handles_rfc3339_offsets_and_thresholds() {
        // 2026-01-02T00:00:00Z
        let target_utc = (days_from_civil(2026, 1, 2) * 86_400) as u64;
        let tok_z = token_with_expiry(Some("2026-01-02T00:00:00Z"));
        let tok_plus = token_with_expiry(Some("2026-01-02T05:30:00+05:30"));
        let tok_minus = token_with_expiry(Some("2026-01-01T19:00:00-05:00"));
        let tok_frac = token_with_expiry(Some("2026-01-02T00:00:00.123456Z"));
        let tok_date_only = token_with_expiry(Some("2026-01-02"));

        for tok in [&tok_z, &tok_plus, &tok_minus, &tok_frac, &tok_date_only] {
            // Exactly at expiry -> Expired
            assert_eq!(tok.expiry_status(target_utc), TokenExpiryStatus::Expired);
            // Past expiry -> Expired
            assert_eq!(
                tok.expiry_status(target_utc + 1),
                TokenExpiryStatus::Expired
            );
            // 1 second before expiry -> ExpiringSoon
            assert_eq!(
                tok.expiry_status(target_utc - 1),
                TokenExpiryStatus::ExpiringSoon
            );
            // Exactly 24h before expiry -> ExpiringSoon
            assert_eq!(
                tok.expiry_status(target_utc - 86_400),
                TokenExpiryStatus::ExpiringSoon
            );
            // 24h + 1s before expiry -> Valid
            assert_eq!(
                tok.expiry_status(target_utc - 86_401),
                TokenExpiryStatus::Valid
            );
        }
    }

    #[test]
    fn hardware_choice_id_roundtrip() {
        for hw in [
            HardwareChoice::Cpu,
            HardwareChoice::GpuT4,
            HardwareChoice::GpuL4,
            HardwareChoice::GpuA100,
            HardwareChoice::GpuH100,
            HardwareChoice::TpuV5e1,
            HardwareChoice::TpuV6e1,
        ] {
            assert_eq!(HardwareChoice::from_id(hw.as_id()), Some(hw));
        }
        assert_eq!(HardwareChoice::from_id("unknown"), None);
    }
}
