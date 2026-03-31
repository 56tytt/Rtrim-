# rtrim 🚀

**rtrim** is a modern, parallel replacement for the classic Linux `fstrim` utility. Built with **Rust**, it focuses on performance, safety, and a superior user experience in the terminal.

Unlike the traditional `fstrim` which processes filesystems sequentially, `rtrim` leverages Rust's concurrency to trim multiple drives simultaneously, making it significantly faster for systems with multiple SSDs/NVMe drives.

![License](https://img.shields.io/badge/license-MIT-blue.svg)
![Rust](https://img.shields.io/badge/language-Rust-orange.svg)

## ✨ Features

- **Parallel Execution:** Discards unused blocks on multiple filesystems at once.
- **Modern TUI:** Beautiful live progress bars and spinners using `indicatif`.
- **Smart Filtering:** Automatically detects real block devices and filters out virtual/pseudo filesystems.
- **Deduplication:** Intelligently handles bind mounts to ensure each physical drive is trimmed only once.
- **Universal Support:** Works seamlessly with XFS, EXT4, BTRFS, and VFAT using universal VFS ioctl calls.
- **Detailed Summary:** Provides a clear, color-coded report of space freed across all devices.

## 🚀 Installation

Ensure you have the Rust toolchain installed.

1. Clone the repository:
   ```bash
   git clone [https://github.com/yourusername/rtrim.git](https://github.com/yourusername/rtrim.git)
   cd rtrim
