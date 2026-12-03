# Driver Updater

A free, portable Windows utility for finding driver updates, checking driver packages, and keeping a way to roll back. Built with Rust and Tauri.

[Download for Windows x64](https://github.com/takeshilp/driver-updater/releases/latest)

## What it does

- Scans connected devices and checks for driver updates through Windows Update.
- Checks local INF, CAB, and ZIP packages against their signed Windows catalogs and matches them to devices.
- Shows an installation plan, saves a copy of the current driver when supported, and records installation and rollback results.
- Keeps a queue of selected updates across app restarts, prepares them one at a time, and pauses when an installation needs review.
- Exports verified packages and device profiles for use with offline PCs.

Extract the release ZIP and run `driver-updater.exe`. Select **Проверить обновления** to scan the PC and search Windows Update. The portable app also checks GitHub Releases for signed updates to itself.

The interface takes visual inspiration from [Roomy](https://github.com/krezio/roomy).
