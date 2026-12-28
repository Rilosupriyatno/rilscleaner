//! Penggunaan GPU: total dan, bila sistem menyediakannya, per proses.

use std::collections::HashMap;

/// Persen (0–100) GPU tersibuk; `None` bila tidak bisa dibaca.
#[cfg(target_os = "macos")]
pub fn total() -> Option<f32> {
    let args = ["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"];
    crate::util::output_of("/usr/sbin/ioreg", &args, crate::util::TOOL_TIMEOUT)
        .and_then(|out| parse_ioreg(&out))
}

/// Persen GPU per PID. Selalu kosong: macOS tidak punya API publik untuk ini.
#[cfg(target_os = "macos")]
pub fn per_process() -> HashMap<u32, f32> {
    HashMap::new()
}

/// Persen (0–100) GPU tersibuk; `None` bila tidak bisa dibaca.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn total() -> Option<f32> {
    let cards = std::fs::read_dir("/sys/class/drm").into_iter().flatten();
    let busy = cards.flatten().filter_map(|card| {
        let path = card.path().join("device/gpu_busy_percent");
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    });
    busiest(busy).or_else(nvidia::total)
}

/// Persen GPU per PID; di Linux hanya tersedia lewat NVML.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn per_process() -> HashMap<u32, f32> {
    nvidia::per_process()
}

/// Persen (0–100) GPU tersibuk; `None` bila tidak bisa dibaca atau pembacaan
/// pertama di thread latar belum selesai.
#[cfg(windows)]
pub fn total() -> Option<f32> {
    nvidia::total().or_else(|| counters::latest().total)
}

/// Persen GPU per PID.
#[cfg(windows)]
pub fn per_process() -> HashMap<u32, f32> {
    let usage = nvidia::per_process();
    if usage.is_empty() {
        counters::latest().per_process
    } else {
        usage
    }
}

/// "Device Utilization %" tertinggi dari keluaran `ioreg -c IOAccelerator`.
pub fn parse_ioreg(out: &str) -> Option<f32> {
    busiest(
        out.split("\"Device Utilization %\"")
            .skip(1)
            .filter_map(|rest| {
                let value = rest.trim_start().strip_prefix('=')?.trim_start();
                let end = value.find(|c: char| !c.is_ascii_digit());
                value[..end.unwrap_or(value.len())].parse().ok()
            }),
    )
}

fn busiest(percents: impl Iterator<Item = f32>) -> Option<f32> {
    percents.reduce(f32::max).map(|p| p.clamp(0.0, 100.0))
}

#[cfg(any(windows, test))]
#[derive(Clone, Default)]
struct Usage {
    total: Option<f32>,
    per_process: HashMap<u32, f32>,
}

/// Baris `pid_<pid>_<mesin> <persen>` dari penghitung "GPU Engine". Seperti
/// Task Manager: beban GPU adalah mesin tersibuk, bukan jumlah semua mesin.
#[cfg(any(windows, test))]
fn parse_engines(out: &str) -> Usage {
    let mut engines: HashMap<&str, f32> = HashMap::new();
    let mut per_process: HashMap<u32, f32> = HashMap::new();
    let samples = out.lines().filter_map(|line| {
        let (instance, percent) = line.trim().rsplit_once(' ')?;
        let (pid, engine) = instance.strip_prefix("pid_")?.split_once('_')?;
        Some((pid.parse().ok()?, engine, percent.parse::<f32>().ok()?))
    });
    for (pid, engine, percent) in samples {
        *engines.entry(engine).or_default() += percent;
        let highest = per_process.entry(pid).or_default();
        *highest = highest.max(percent).min(100.0);
    }
    Usage {
        total: busiest(engines.into_values()),
        per_process,
    }
}

/// Penghitung kinerja Windows lewat PowerShell. Satu pembacaan butuh lebih dari
/// satu detik, jadi berjalan di thread sendiri dan pemanggil mendapat hasil
/// terakhir.
#[cfg(windows)]
mod counters {
    use super::{Usage, parse_engines};
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    const INTERVAL: Duration = Duration::from_secs(3);
    const TIMEOUT: Duration = Duration::from_secs(10);
    const SCRIPT: &str = r#"(Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples | ForEach-Object { "$($_.InstanceName) $($_.CookedValue)" }"#;

    #[derive(Default)]
    struct State {
        usage: Usage,
        started: Option<Instant>,
        running: bool,
    }

    static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

    fn state() -> MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn latest() -> Usage {
        let mut current = state();
        if !current.running && current.started.is_none_or(|at| at.elapsed() >= INTERVAL) {
            current.running = true;
            current.started = Some(Instant::now());
            std::thread::spawn(|| {
                let usage = read();
                let mut current = state();
                current.usage = usage;
                current.running = false;
            });
        }
        current.usage.clone()
    }

    fn read() -> Usage {
        let powershell = crate::remove::powershell_path(std::env::var("SystemRoot").ok());
        let args = ["-NoProfile", "-NonInteractive", "-Command", SCRIPT];
        crate::util::output_of(&powershell, &args, TIMEOUT)
            .map(|out| parse_engines(&out))
            .unwrap_or_default()
    }
}

#[cfg(all(feature = "nvidia", any(windows, target_os = "linux")))]
mod nvidia {
    use nvml_wrapper::{Device, Nvml};
    use std::collections::HashMap;
    use std::sync::LazyLock;
    use std::time::{Duration, SystemTime};

    /// Hanya sampel selama ini ke belakang yang dianggap masih berlaku.
    const RECENT: Duration = Duration::from_secs(3);

    static NVML: LazyLock<Option<Nvml>> = LazyLock::new(|| {
        let mut builder = Nvml::builder();
        // Nama tanpa ".1" hanya ada bila paket pengembangan terpasang.
        if cfg!(target_os = "linux") {
            builder.lib_path("libnvidia-ml.so.1".as_ref());
        }
        builder.init().ok()
    });

    fn devices() -> impl Iterator<Item = Device<'static>> {
        NVML.iter().flat_map(|nvml| {
            let count = nvml.device_count().unwrap_or(0);
            (0..count).filter_map(|i| nvml.device_by_index(i).ok())
        })
    }

    pub fn total() -> Option<f32> {
        super::busiest(devices().filter_map(|d| Some(d.utilization_rates().ok()?.gpu as f32)))
    }

    pub fn per_process() -> HashMap<u32, f32> {
        let since = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(RECENT);
        let since = u64::try_from(since.as_micros()).unwrap_or(0);
        let mut usage: HashMap<u32, f32> = HashMap::new();
        for device in devices() {
            let mut samples = device.process_utilization_stats(since).unwrap_or_default();
            samples.sort_by_key(|s| s.timestamp);
            // Satu PID bisa punya beberapa sampel; yang terbaru menang.
            let latest: HashMap<_, _> = samples.iter().map(|s| (s.pid, s.sm_util)).collect();
            for (pid, percent) in latest {
                let highest = usage.entry(pid).or_default();
                *highest = highest.max(percent as f32).min(100.0);
            }
        }
        usage
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(feature = "nvidia", any(windows, target_os = "linux"))
)))]
mod nvidia {
    use std::collections::HashMap;

    pub fn total() -> Option<f32> {
        None
    }

    pub fn per_process() -> HashMap<u32, f32> {
        HashMap::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioreg_reads_device_utilization() {
        let out = r#"    "PerformanceStatistics" = {"Tiler Utilization %"=12,"Device Utilization %"=37,"Renderer Utilization %"=9}"#;
        assert_eq!(parse_ioreg(out), Some(37.0));
        assert_eq!(parse_ioreg(r#""Device Utilization %" = 5"#), Some(5.0));
    }

    #[test]
    fn ioreg_uses_busiest_gpu_and_caps_at_100() {
        let out = "\"Device Utilization %\"=3\n\"Device Utilization %\"=41\n";
        assert_eq!(parse_ioreg(out), Some(41.0));
        assert_eq!(parse_ioreg("\"Device Utilization %\"=250"), Some(100.0));
    }

    #[test]
    fn ioreg_without_utilization_is_none() {
        assert_eq!(parse_ioreg(""), None);
        assert_eq!(parse_ioreg("\"Device Utilization %\"=?"), None);
        assert_eq!(parse_ioreg("\"Renderer Utilization %\"=9"), None);
    }

    #[test]
    fn engine_counters_are_summed_per_engine() {
        let out = "pid_10_luid_0x0_0x1_phys_0_eng_0_engtype_3d 20.5\r\n\
                   pid_10_luid_0x0_0x1_phys_0_eng_1_engtype_copy 5\r\n\
                   pid_20_luid_0x0_0x1_phys_0_eng_0_engtype_3d 30\r\n\
                   garbage\r\n\
                   pid_x_luid_0x0 9\r\n";
        let usage = parse_engines(out);
        assert_eq!(usage.total, Some(50.5));
        assert_eq!(usage.per_process, HashMap::from([(10, 20.5), (20, 30.0)]));
    }

    #[test]
    fn engine_counters_absent_is_none() {
        assert_eq!(parse_engines("").total, None);
    }

    #[test]
    fn total_is_a_percentage_when_known() {
        assert!(total().is_none_or(|t| (0.0..=100.0).contains(&t)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_has_no_per_process_usage() {
        assert!(per_process().is_empty());
    }
}
