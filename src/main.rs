use clap::{Arg, ArgAction, Command};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use owo_colors::OwoColorize;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

// ─── FITRIM ioctl ─────────────────────────────────────────────────────────────
// The universal VFS FITRIM ioctl (works on XFS, BTRFS, EXT4, VFAT, etc.)
// Pre-calculated hex value to avoid any bit-shifting issues!
const FITRIM: u64 = 0xC0185879;

#[repr(C)]
struct FstrimRange {
    start: u64,
    len: u64,
    minlen: u64,
}

// ─── Data structures ──────────────────────────────────────────────────────────
#[derive(Debug, Clone)]
struct MountInfo {
    device: String,
    mountpoint: String,
    fstype: String,
}

#[derive(Debug, Clone)]
struct DiskInfo {
    block_dev: String,
    supports_trim: bool,
    discard_granularity: u64,
    discard_max_bytes: u64,
    rotational: bool,
    size_bytes: u64,
}

#[derive(Debug)]
struct TrimResult {
    mountpoint: String,
    device: String,
    fstype: String,
    disk_info: Option<DiskInfo>,
    fs_total: Option<u64>,
    fs_free: Option<u64>,
    trimmed_bytes: Option<u64>,
    error: Option<String>,
    skipped: bool,
    skip_reason: Option<String>,
}

// ─── /proc/mounts ─────────────────────────────────────────────────────────────
fn read_proc_mounts() -> Vec<MountInfo> {
    let content = fs::read_to_string("/proc/mounts").unwrap_or_default();
    content
    .lines()
    .filter_map(|line| {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            return None;
        }
        let fstype = parts[2];
        if matches!(
            fstype,
            "proc" | "sysfs" | "devtmpfs" | "devpts" | "cgroup" | "cgroup2"
            | "pstore" | "hugetlbfs" | "mqueue" | "debugfs" | "tracefs"
            | "securityfs" | "configfs" | "fusectl" | "efivarfs" | "bpf"
            | "ramfs" | "tmpfs" | "overlay" | "autofs" | "squashfs"
        ) {
            return None;
        }
        Some(MountInfo {
            device: parts[0].to_string(),
             mountpoint: parts[1].to_string(),
             fstype: fstype.to_string(),
        })
    })
    .collect()
}

// ─── /sys/block helpers ───────────────────────────────────────────────────────
fn get_block_device_name(device: &str) -> Option<String> {
    let name = Path::new(device).file_name()?.to_str()?.to_string();
    let block = if name.contains("nvme") {
        name.rsplitn(2, 'p').last().unwrap_or(&name).to_string()
    } else {
        name.trim_end_matches(|c: char| c.is_ascii_digit()).to_string()
    };
    if block.is_empty() { None } else { Some(block) }
}

fn read_sys_u64(path: &str) -> Option<u64> {
    fs::read_to_string(path)
    .ok()
    .and_then(|s| s.trim().parse().ok())
}

fn get_disk_info(device: &str) -> Option<DiskInfo> {
    let block_dev = get_block_device_name(device)?;
    let sys = format!("/sys/block/{}", block_dev);
    if !Path::new(&sys).exists() {
        return None;
    }
    let discard_granularity =
    read_sys_u64(&format!("{}/queue/discard_granularity", sys)).unwrap_or(0);
    let discard_max_bytes =
    read_sys_u64(&format!("{}/queue/discard_max_bytes", sys)).unwrap_or(0);
    let rotational = read_sys_u64(&format!("{}/queue/rotational", sys))
    .map(|v| v == 1)
    .unwrap_or(true);
    let size_bytes = read_sys_u64(&format!("{}/size", sys))
    .map(|s| s * 512)
    .unwrap_or(0);
    Some(DiskInfo {
        block_dev,
         supports_trim: discard_granularity > 0 && discard_max_bytes > 0,
         discard_granularity,
         discard_max_bytes,
         rotational,
         size_bytes,
    })
}

fn get_fs_stats(mountpoint: &str) -> Option<(u64, u64)> {
    let path = std::ffi::CString::new(mountpoint).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(path.as_ptr(), &mut stat) };
    if ret != 0 {
        return None;
    }
    let total = stat.f_blocks * stat.f_frsize;
    let free = stat.f_bfree * stat.f_frsize;
    Some((total, free))
}

// ─── FITRIM ioctl ─────────────────────────────────────────────────────────────
fn do_trim(mountpoint: &str, offset: u64, len: u64, minlen: u64) -> Result<u64, String> {
    use std::os::unix::io::AsRawFd;
    let file = fs::File::open(mountpoint)
    .map_err(|e| format!("open failed: {}", e))?;
    let mut range = FstrimRange {
        start: offset,
        len: if len == 0 { u64::MAX } else { len },
        minlen,
    };
    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
                    FITRIM as libc::c_ulong,
                    &mut range as *mut _,
        )
    };
    if ret < 0 {
        Err(format!("{}", std::io::Error::last_os_error()))
    } else {
        Ok(range.len)
    }
}

// ─── Format helpers ───────────────────────────────────────────────────────────
fn fmt_bytes(bytes: u64) -> String {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const KIB: u64 = 1 << 10;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{} B", bytes)
    }
}

fn disk_type(info: &DiskInfo) -> &'static str {
    if info.block_dev.starts_with("nvme") {
        "NVMe SSD"
    } else if !info.rotational {
        "SATA SSD"
    } else {
        "HDD"
    }
}

// ─── Worker: one per thread ───────────────────────────────────────────────────
fn trim_worker(
    mount: MountInfo,
    offset: u64,
    length: u64,
    minlen: u64,
    dry_run: bool,
    pb: ProgressBar,
) -> TrimResult {
    pb.set_message(format!("checking {}", mount.mountpoint));
    pb.enable_steady_tick(Duration::from_millis(80));

    // 1. Disk info from /sys
    let disk_info = get_disk_info(&mount.device);

    // 2. TRIM support check
    if let Some(ref d) = disk_info {
        if !d.supports_trim {
            pb.finish_with_message(format!(
                "⊘  {} – no TRIM support ({})",
                                           mount.mountpoint,
                                           disk_type(d)
            ));
            return TrimResult {
                mountpoint: mount.mountpoint,
                device: mount.device,
                fstype: mount.fstype,
                disk_info,
                fs_total: None,
                fs_free: None,
                trimmed_bytes: None,
                error: None,
                skipped: true,
                skip_reason: Some("device does not support discard".into()),
            };
        }
    }

    // 3. FS stats via statvfs
    pb.set_message(format!("stat   {}", mount.mountpoint));
    let (fs_total, fs_free) = match get_fs_stats(&mount.mountpoint) {
        Some((t, f)) => (Some(t), Some(f)),
        None => (None, None),
    };

    // 4. Trim or dry-run
    if dry_run {
        pb.finish_with_message(format!("✓  {} [dry-run, no changes]", mount.mountpoint));
        return TrimResult {
            mountpoint: mount.mountpoint,
            device: mount.device,
            fstype: mount.fstype,
            disk_info,
            fs_total,
            fs_free,
            trimmed_bytes: Some(0),
            error: None,
            skipped: false,
            skip_reason: None,
        };
    }

    pb.set_message(format!("trim   {}", mount.mountpoint));

    match do_trim(&mount.mountpoint, offset, length, minlen) {
        Ok(trimmed) => {
            pb.finish_with_message(format!(
                "✓  {} → freed {}",
                mount.mountpoint,
                fmt_bytes(trimmed)
            ));
            TrimResult {
                mountpoint: mount.mountpoint,
                device: mount.device,
                fstype: mount.fstype,
                disk_info,
                fs_total,
                fs_free,
                trimmed_bytes: Some(trimmed),
                error: None,
                skipped: false,
                skip_reason: None,
            }
        }
        Err(e) => {
            pb.finish_with_message(format!("✗  {} – {}", mount.mountpoint, e));
            TrimResult {
                mountpoint: mount.mountpoint,
                device: mount.device,
                fstype: mount.fstype,
                disk_info,
                fs_total,
                fs_free,
                trimmed_bytes: None,
                error: Some(e),
                skipped: false,
                skip_reason: None,
            }
        }
    }
}

// ─── Summary table ────────────────────────────────────────────────────────────
fn print_summary(results: &[TrimResult], dry_run: bool, verbose: bool) {
    let sep = "─".repeat(66);
    println!("\n{}", sep.dimmed());
    println!("{}", "  SUMMARY".bold().cyan());
    println!("{}", sep.dimmed());

    let mut total_trimmed: u64 = 0;

    for r in results {
        let disk_label = r
        .disk_info
        .as_ref()
        .map(|d| format!("{} ({})", disk_type(d), d.block_dev))
        .unwrap_or_else(|| "unknown".into());

        let status = if r.skipped {
            format!(
                "⊘  SKIPPED    {}",
                r.skip_reason.as_deref().unwrap_or("")
            )
                .yellow()
                .to_string()
        } else if let Some(ref e) = r.error {
            format!("✗  ERROR      {}", e).red().to_string()
        } else if dry_run {
            "✓  DRY-RUN   (no changes made)".bold().yellow().to_string()
        } else {
            let tb = r.trimmed_bytes.unwrap_or(0);
            total_trimmed += tb;
            format!("✓  trimmed    {}", fmt_bytes(tb)).green().to_string()
        };

        println!(
            "\n  {} {}",
            r.mountpoint.bold(),
                 format!("[{}]", r.fstype).dimmed()
        );
        println!("    device   : {}", r.device);
        println!("    disk     : {}", disk_label);

        if let Some(ref d) = r.disk_info {
            if d.size_bytes > 0 {
                println!("    disk size: {}", fmt_bytes(d.size_bytes));
            }
        }

        if let (Some(total), Some(free)) = (r.fs_total, r.fs_free) {
            let used = total.saturating_sub(free);
            let pct = if total > 0 { used * 100 / total } else { 0 };
            println!(
                "    space    : {} free / {} total  ({}% used)",
                     fmt_bytes(free),
                     fmt_bytes(total),
                     pct
            );
        }

        if verbose {
            if let Some(ref d) = r.disk_info {
                println!(
                    "    discard  : granularity={}  max={}",
                    fmt_bytes(d.discard_granularity),
                         fmt_bytes(d.discard_max_bytes)
                );
            }
        }

        println!("    status   : {}", status);
    }

    println!("\n{}", sep.dimmed());

    let ok      = results.iter().filter(|r| !r.skipped && r.error.is_none()).count();
    let skipped = results.iter().filter(|r| r.skipped).count();
    let errors  = results.iter().filter(|r| r.error.is_some()).count();

    println!(
        "  processed: {}   ok: {}   skipped: {}   errors: {}",
        results.len().to_string().bold(),
             ok.to_string().green().to_string(),
             skipped.to_string().yellow().to_string(),
             errors.to_string().red().to_string(),
    );

    if !dry_run && total_trimmed > 0 {
        println!(
            "  total freed: {}",
            fmt_bytes(total_trimmed).bold().green().to_string()
        );
    }

    println!("{}\n", sep.dimmed());
}

// ─── main ─────────────────────────────────────────────────────────────────────
fn main() {
    let matches = Command::new("rtrim")
    .version("0.3.0")
    .about("Modern fstrim – parallel TRIM with live progress bars")
    .arg(
        Arg::new("all")
        .short('a')
        .long("all")
        .help("Trim all mounted real filesystems")
        .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("fstab")
        .short('A')
        .long("fstab")
        .help("Trim filesystems from /etc/fstab (uses /proc/mounts)")
        .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("offset")
        .short('o')
        .long("offset")
        .value_name("BYTES")
        .default_value("0")
        .help("Offset in bytes to start discarding from"),
    )
    .arg(
        Arg::new("length")
        .short('l')
        .long("length")
        .value_name("BYTES")
        .default_value("0")
        .help("Bytes to discard (0 = entire filesystem)"),
    )
    .arg(
        Arg::new("minimum")
        .short('m')
        .long("minimum")
        .value_name("BYTES")
        .default_value("0")
        .help("Minimum free extent length to discard"),
    )
    .arg(
        Arg::new("verbose")
        .short('v')
        .long("verbose")
        .help("Show discard granularity/max in summary")
        .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("dry_run")
        .short('n')
        .long("dry-run")
        .help("Simulate everything, skip actual ioctl")
        .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("mount")
        .value_name("MOUNTPOINT")
        .help("Specific mount point to trim")
        .required_unless_present_any(&["all", "fstab"]),
    )
    .get_matches();

    let dry     = matches.get_flag("dry_run");
    let verbose = matches.get_flag("verbose");
    let offset: u64 = matches.get_one::<String>("offset").and_then(|s| s.parse().ok()).unwrap_or(0);
    let length: u64 = matches.get_one::<String>("length").and_then(|s| s.parse().ok()).unwrap_or(0);
    let minlen: u64 = matches.get_one::<String>("minimum").and_then(|s| s.parse().ok()).unwrap_or(0);

    // Header
    println!();
    println!("{}", "  rtrim v0.3 – parallel fstrim replacement".bold().cyan());
    if dry {
        println!("{}", "  ⚠  DRY-RUN – no actual trimming".bold().yellow());
    }
    println!();

    // Collect targets
    let mounts: Vec<MountInfo> = if matches.get_flag("all") || matches.get_flag("fstab") {
        let m = read_proc_mounts();
        if m.is_empty() {
            eprintln!("{}", "No real filesystems found in /proc/mounts".yellow());
            return;
        }

        // --- התיקון: סינון כפילויות (Deduplication) ---
        // נשמור רק נקודת עיגון אחת לכל כונן פיזי/לוגי
        use std::collections::HashMap;
        let mut unique_mounts: HashMap<String, MountInfo> = HashMap::new();

        for mount in m {
            // נעדיף תמיד לשמור את הנתיב הקצר ביותר (למשל "/" עדיף על "/var/lib/flatpak")
            // כי הנתיב הקצר ביותר הוא בדרך כלל תיקיית השורש האמיתית ולא איזה קובץ פנימי
            if let Some(existing) = unique_mounts.get(&mount.device) {
                if mount.mountpoint.len() < existing.mountpoint.len() {
                    unique_mounts.insert(mount.device.clone(), mount.clone());
                }
            } else {
                unique_mounts.insert(mount.device.clone(), mount);
            }
        }

        unique_mounts.into_values().collect()
    } else {
        let mp = matches.get_one::<String>("mount").unwrap().clone();
        let all = read_proc_mounts();
        if let Some(found) = all.into_iter().find(|m| m.mountpoint == mp || m.device == mp) {
            vec![found]
        } else {
            vec![MountInfo {
                device: mp.clone(),
                mountpoint: mp,
                fstype: "unknown".into(),
            }]
        }
    };

    println!(
        "  {} {} filesystem(s) – running in parallel\n",
             "→".cyan(),
             mounts.len().to_string().bold()
    );

    // MultiProgress: one spinner per mount, all live at once
    let mp = Arc::new(MultiProgress::new());

    let style = ProgressStyle::with_template("  {spinner:.cyan} {wide_msg}")
    .unwrap()
    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", " "]);

    // Spawn one thread per mount
    let handles: Vec<thread::JoinHandle<TrimResult>> = mounts
    .into_iter()
    .map(|mount| {
        let mp_clone = Arc::clone(&mp);
        let pb = mp_clone.add(ProgressBar::new_spinner());
        pb.set_style(style.clone());
        pb.set_message(format!("waiting  {}", mount.mountpoint));

        thread::spawn(move || trim_worker(mount, offset, length, minlen, dry, pb))
    })
    .collect();

    // Collect results (join all threads)
    let mut results: Vec<TrimResult> = handles
    .into_iter()
    .map(|h| {
        h.join().unwrap_or_else(|_| TrimResult {
            mountpoint: "?".into(),
                                device: "?".into(),
                                fstype: "?".into(),
                                disk_info: None,
                                fs_total: None,
                                fs_free: None,
                                trimmed_bytes: None,
                                error: Some("thread panicked".into()),
                                skipped: false,
                                skip_reason: None,
        })
    })
    .collect();

    // Sort by mountpoint for clean output
    results.sort_by(|a, b| a.mountpoint.cmp(&b.mountpoint));

    print_summary(&results, dry, verbose);
}
