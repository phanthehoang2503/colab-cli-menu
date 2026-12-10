use serde::Deserialize;

use crate::domain::{AppError, AppResult};
use crate::infra::ssh::{shell_single_quote, SshTransport};
use crate::ports::CommandRunner;

const SNAPSHOT_MARKER: &str = "COLAB_MENU_SNAPSHOT:";

const SNAPSHOT_PY: &str = r#"import json, shutil, subprocess

gpus = []
try:
    out = subprocess.check_output(
        [
            "nvidia-smi",
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ],
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=5,
    )
    for line in out.strip().splitlines():
        parts = [p.strip() for p in line.split(",")]
        if len(parts) >= 4:
            def to_int(v, default=0):
                try:
                    return int(float(v))
                except Exception:
                    return default
            temp = to_int(parts[4], -1) if len(parts) >= 5 else -1
            gpus.append({
                "name": parts[0],
                "util_pct": max(0, min(100, to_int(parts[1]))),
                "mem_used_mb": max(0, to_int(parts[2])),
                "mem_total_mb": max(0, to_int(parts[3])),
                "temp_c": temp if temp >= 0 else None,
            })
except Exception:
    pass

ram_total_mb = 0
ram_used_mb = 0
try:
    info = {}
    with open("/proc/meminfo", "r") as f:
        for line in f:
            if ":" in line:
                k, v = line.split(":", 1)
                tok = v.strip().split()
                if tok:
                    info[k] = int(tok[0])
    total_kb = info.get("MemTotal", 0)
    avail_kb = info.get("MemAvailable", info.get("MemFree", 0))
    ram_total_mb = total_kb // 1024
    ram_used_mb = max(0, (total_kb - avail_kb) // 1024)
except Exception:
    pass

disk_used_gb = 0.0
disk_total_gb = 0.0
disk_free_gb = 0.0
try:
    du = shutil.disk_usage("/content")
    gb = 1024.0 ** 3
    disk_total_gb = round(du.total / gb, 2)
    disk_used_gb = round(du.used / gb, 2)
    disk_free_gb = round(du.free / gb, 2)
except Exception:
    pass

procs = []
try:
    ps_out = subprocess.check_output(
        ["ps", "-eo", "pid,pcpu,pmem,args", "--sort=-pcpu"],
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=5,
    )
    for line in ps_out.splitlines()[1:]:
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        cmd = parts[3]
        low = cmd.lower()
        if "python" not in low:
            continue
        if "COLAB_MENU_SNAPSHOT:" in cmd or "ps -eo pid" in cmd:
            continue
        if len(cmd) > 64:
            cmd = cmd[:61] + "..."
        try:
            pid = int(parts[0])
        except Exception:
            continue
        procs.append({
            "pid": pid,
            "cpu_pct": parts[1],
            "mem_pct": parts[2],
            "command": cmd,
        })
        if len(procs) >= 5:
            break
except Exception:
    pass

payload = {
    "gpus": gpus,
    "ram_used_mb": ram_used_mb,
    "ram_total_mb": ram_total_mb,
    "disk_used_gb": disk_used_gb,
    "disk_total_gb": disk_total_gb,
    "disk_free_gb": disk_free_gb,
    "python_procs": procs,
}
print("COLAB_MENU_SNAPSHOT:" + json.dumps(payload))
"#;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GpuInfo {
    pub name: String,
    pub util_pct: u32,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    pub temp_c: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProcInfo {
    pub pid: u32,
    pub cpu_pct: String,
    pub mem_pct: String,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RuntimeSnapshot {
    pub gpus: Vec<GpuInfo>,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub disk_used_gb: f64,
    pub disk_total_gb: f64,
    pub disk_free_gb: f64,
    pub python_procs: Vec<ProcInfo>,
}

pub fn parse_runtime_snapshot(output: &str) -> AppResult<RuntimeSnapshot> {
    let json_line = output
        .lines()
        .rev()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .find(SNAPSHOT_MARKER)
                .map(|idx| trimmed[idx + SNAPSHOT_MARKER.len()..].trim())
        })
        .ok_or_else(|| {
            AppError::Gateway("Snapshot marker not found in runtime output".to_string())
        })?;

    serde_json::from_str::<RuntimeSnapshot>(json_line)
        .map_err(|e| AppError::Gateway(format!("Failed to parse snapshot JSON: {e}")))
}

pub fn fetch_runtime_snapshot(
    runner: &dyn CommandRunner,
    colab_bin: &str,
    session: &str,
) -> AppResult<RuntimeSnapshot> {
    let primary = runner.run_capture(
        colab_bin,
        &["exec", "--timeout", "20", "-s", session],
        Some(SNAPSHOT_PY),
    );

    if let Ok(out) = &primary {
        if out.success() {
            if let Ok(snapshot) = parse_runtime_snapshot(&out.stdout) {
                return Ok(snapshot);
            }
        }
    }

    let ssh_cmd = format!("python3 -c {}", shell_single_quote(SNAPSHOT_PY));
    let ssh_out = SshTransport::new(colab_bin).run_capture_with_retry(runner, session, &ssh_cmd)?;
    parse_runtime_snapshot(&ssh_out.stdout)
}

fn render_bar(used: f64, total: f64, width: usize) -> (String, u32) {
    let pct = if total > 0.0 {
        ((used / total) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        0
    };
    let filled = if total > 0.0 {
        (((used / total) * width as f64).round() as usize).min(width)
    } else {
        0
    };
    let empty = width.saturating_sub(filled);
    let bar = format!("[{}{}]", "█".repeat(filled), "░".repeat(empty));
    (bar, pct)
}

pub fn format_runtime_snapshot(snapshot: &RuntimeSnapshot) -> String {
    const BAR_WIDTH: usize = 16;
    let mut lines = Vec::new();

    if snapshot.gpus.is_empty() {
        lines.push("  GPU:   (No NVIDIA GPU detected — CPU / TPU runtime)".to_string());
    } else {
        for (i, gpu) in snapshot.gpus.iter().enumerate() {
            let (util_bar, util_pct) = render_bar(gpu.util_pct as f64, 100.0, BAR_WIDTH);
            let temp_str = gpu.temp_c.map(|t| format!(" · {t}°C")).unwrap_or_default();
            lines.push(format!(
                "  GPU {i}: {} {util_pct:>3}%  {}{temp_str}",
                util_bar, gpu.name
            ));

            let (vram_bar, vram_pct) =
                render_bar(gpu.mem_used_mb as f64, gpu.mem_total_mb as f64, BAR_WIDTH);
            lines.push(format!(
                "  VRAM:  {vram_bar} {vram_pct:>3}%  {} / {} MB",
                gpu.mem_used_mb, gpu.mem_total_mb
            ));
        }
    }

    let (ram_bar, ram_pct) = render_bar(
        snapshot.ram_used_mb as f64,
        snapshot.ram_total_mb as f64,
        BAR_WIDTH,
    );
    lines.push(format!(
        "  RAM:   {ram_bar} {ram_pct:>3}%  {:.1} / {:.1} GB",
        snapshot.ram_used_mb as f64 / 1024.0,
        snapshot.ram_total_mb as f64 / 1024.0
    ));

    let (disk_bar, disk_pct) = render_bar(snapshot.disk_used_gb, snapshot.disk_total_gb, BAR_WIDTH);
    lines.push(format!(
        "  Disk:  {disk_bar} {disk_pct:>3}%  {:.1} / {:.1} GB ({:.1} GB free on /content)",
        snapshot.disk_used_gb, snapshot.disk_total_gb, snapshot.disk_free_gb
    ));

    lines.push(String::new());
    lines.push("  Top Python Processes:".to_string());
    if snapshot.python_procs.is_empty() {
        lines.push("    (No Python workloads running)".to_string());
    } else {
        lines.push(format!(
            "    {:<7} {:>6} {:>6}  Command",
            "PID", "CPU%", "MEM%"
        ));
        for p in &snapshot.python_procs {
            lines.push(format!(
                "    {:<7} {:>6} {:>6}  {}",
                p.pid, p.cpu_pct, p.mem_pct, p.command
            ));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::CommandOutput;

    struct MockRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        outputs: Mutex<VecDeque<AppResult<CommandOutput>>>,
    }

    impl MockRunner {
        fn new(outputs: Vec<AppResult<CommandOutput>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                outputs: Mutex::new(outputs.into()),
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run_capture(
            &self,
            program: &str,
            args: &[&str],
            _stdin_data: Option<&str>,
        ) -> AppResult<CommandOutput> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
            ));
            self.outputs.lock().unwrap().pop_front().unwrap()
        }

        fn run_interactive(&self, _program: &str, _args: &[&str]) -> AppResult<i32> {
            Ok(0)
        }

        fn run_streaming(
            &self,
            _program: &str,
            _args: &[&str],
            _stdin_data: Option<&str>,
        ) -> AppResult<i32> {
            Ok(0)
        }

        fn normalize_local_path(&self, raw: &str) -> String {
            raw.to_string()
        }
    }

    #[test]
    fn parse_runtime_snapshot_handles_noisy_prefix_and_validates_json() {
        let noisy = "Executing code...\nCOLAB_MENU_SNAPSHOT:{\"gpus\":[{\"name\":\"NVIDIA T4\",\"util_pct\":62,\"mem_used_mb\":7680,\"mem_total_mb\":15360,\"temp_c\":68}],\"ram_used_mb\":4096,\"ram_total_mb\":13000,\"disk_used_gb\":32.5,\"disk_total_gb\":78.2,\"disk_free_gb\":45.7,\"python_procs\":[{\"pid\":421,\"cpu_pct\":\"98.5\",\"mem_pct\":\"12.3\",\"command\":\"python train.py\"}]}\n";
        let snap = parse_runtime_snapshot(noisy).unwrap();
        assert_eq!(snap.gpus.len(), 1);
        assert_eq!(snap.gpus[0].name, "NVIDIA T4");
        assert_eq!(snap.gpus[0].util_pct, 62);
        assert_eq!(snap.python_procs[0].pid, 421);

        assert!(parse_runtime_snapshot("no marker here").is_err());
        assert!(parse_runtime_snapshot("COLAB_MENU_SNAPSHOT:{bad json").is_err());
    }

    #[test]
    fn format_runtime_snapshot_renders_gpu_and_cpu_layouts() {
        let gpu_snap = RuntimeSnapshot {
            gpus: vec![GpuInfo {
                name: "Tesla T4".to_string(),
                util_pct: 50,
                mem_used_mb: 7500,
                mem_total_mb: 15000,
                temp_c: Some(64),
            }],
            ram_used_mb: 6144,
            ram_total_mb: 12288,
            disk_used_gb: 25.0,
            disk_total_gb: 100.0,
            disk_free_gb: 75.0,
            python_procs: vec![ProcInfo {
                pid: 123,
                cpu_pct: "45.0".to_string(),
                mem_pct: "10.2".to_string(),
                command: "python train.py".to_string(),
            }],
        };
        let rendered_gpu = format_runtime_snapshot(&gpu_snap);
        assert!(rendered_gpu.contains("Tesla T4"));
        assert!(rendered_gpu.contains("64°C"));
        assert!(rendered_gpu.contains("7500 / 15000 MB"));
        assert!(rendered_gpu.contains("python train.py"));

        let cpu_snap = RuntimeSnapshot {
            gpus: Vec::new(),
            ram_used_mb: 2048,
            ram_total_mb: 8192,
            disk_used_gb: 10.0,
            disk_total_gb: 50.0,
            disk_free_gb: 40.0,
            python_procs: Vec::new(),
        };
        let rendered_cpu = format_runtime_snapshot(&cpu_snap);
        assert!(rendered_cpu.contains("No NVIDIA GPU detected"));
        assert!(rendered_cpu.contains("No Python workloads running"));
    }

    #[test]
    fn fetch_runtime_snapshot_uses_exec_primary_and_falls_back_to_ssh() {
        let json_line = "COLAB_MENU_SNAPSHOT:{\"gpus\":[],\"ram_used_mb\":1024,\"ram_total_mb\":4096,\"disk_used_gb\":5.0,\"disk_total_gb\":50.0,\"disk_free_gb\":45.0,\"python_procs\":[]}";

        let exec_ok = MockRunner::new(vec![Ok(CommandOutput {
            status_code: 0,
            stdout: json_line.to_string(),
            stderr: String::new(),
        })]);
        let snap = fetch_runtime_snapshot(&exec_ok, "/bin/colab", "s1").unwrap();
        assert_eq!(snap.ram_total_mb, 4096);
        assert_eq!(exec_ok.calls.lock().unwrap()[0].0, "/bin/colab");

        let fallback = MockRunner::new(vec![
            Ok(CommandOutput {
                status_code: 1,
                stdout: String::new(),
                stderr: "exec timeout".to_string(),
            }),
            Ok(CommandOutput {
                status_code: 0,
                stdout: json_line.to_string(),
                stderr: String::new(),
            }),
        ]);
        let snap2 = fetch_runtime_snapshot(&fallback, "/bin/colab", "s1").unwrap();
        assert_eq!(snap2.ram_used_mb, 1024);
        let calls = fallback.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "/bin/colab");
        assert_eq!(calls[1].0, "ssh");
    }
}
