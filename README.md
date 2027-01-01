# S4 Sample Manager

> **Disclaimer:** This is an independent, unofficial community tool built for Torso S-4 users. It is not affiliated with, endorsed by, or supported by Torso Electronics.

S4 Sample Manager is a lightweight, cross-platform desktop utility built with **Tauri, Rust, and React** that helps you safely offload, organize, and clean up samples across your Torso S-4's internal storage and external USB flash drives—supporting **DISC**, **POLY**, and **TAPE** devices without breaking your existing `.s4project` files.

---

## Why This Tool Exists
The Torso S-4 sampler currently does not include an on-device file manager to move samples between internal storage and an external USB drive, nor does it offer a quick way to purge orphaned audio files that are no longer referenced by any project. Because S-4 projects reference audio files by their exact file path across tracks, moving them manually will require reloading every moved sample for every track in every scene in the project.
Also initial (MK1) version of S-4 has only 4Gb memory and if you're reckless during creative process like me then those 4Gb will be filled rather quickly :)

S4 Sample Manager solves this by scanning your S-4's `projects/` directory across **DISC**, **POLY**, and **TAPE** devices, mapping every sample referenced in your projects, automatically updating project file paths during migrations, and safely identifying unused samples on both internal and external storage for cleanup.

---

## Key Features
* **DISC, POLY & TAPE Device Support:** Parses `.s4project` track configurations for **DISC** (`"library_sample_path"` field in `project.json`), **POLY** (`"sample_path"` field in a `poly` object), and **TAPE** (`"sample_path"` field in a `tape` object) devices so no active sample references are missed.
* **Safe Migration & Automatic Path Rewriting:** Copies selected samples from internal storage to a FAT32-formatted USB flash drive, verifies file integrity, and updates project references across DISC, POLY, and TAPE devices so your projects load cleanly.
* **Unused Sample Cleanup (Internal & USB):** Scans both the S-4 internal drive and connected USB flash drives for unreferenced audio files, allowing you to select orphaned samples for removal.
* **Cross-Platform USB Handling:** **Should** work across **Linux**, **macOS**, and **Windows**, however I tested it only on mine Ubuntu 26.04.

---

## Installation
Download the latest installer for your operating system from the **Releases** page of this repository:

* **Linux:** `.AppImage` or `.deb`
* **macOS:** `.dmg` (Universal Apple Silicon & Intel)
* **Windows:** `.msi` or `.exe`

### First-Launch Security Notes (Unsigned Open-Source Builds)
Because this is a free, community-maintained open-source project without paid commercial code-signing certificates, your OS may show a security prompt on first launch:

* **macOS:** If macOS reports that the app is from an unidentified developer or damaged, right-click the app and choose **Open**, or run:
  ```bash
  xattr -cr "/Applications/S4 Sample Manager.app"
  ```
* **Windows:** Click **More info -> Run anyway** on the Windows Defender SmartScreen prompt.
* **Linux:** Make the AppImage executable before running:
  ```bash
  chmod +x S4-Sample-Manager_*.AppImage
  ./S4-Sample-Manager_*.AppImage
  ```

---

## Usage Guide
> **Warning:** I checked it on my Ubuntu 26.04 and it didn't brick my S4 and that's good :) Nevertheless, always back up your S-4 drive and USB flash drive before modifying or deleting files. Copy your entire `projects/` and `samples/` folders to your computer before running any transfer or cleanup operation. 
1. **Connect your Torso S-4** to your computer via USB-C and enable **USB Mass Storage Mode** on the hardware (`CONFIG` -> `SYSTEM` -> `USB MASS STORAGE` -> `YES`).
2. **Plug in your external USB flash drive** (formatted as **FAT32** for S-4 hardware compatibility) when moving samples or cleaning USB storage.
3. **Launch S4 Sample Manager**. Use **Choose S-4 folder** to select the mounted S-4 root—the folder that contains both `SAMPLES` and `PROJECTS`. Use **Choose USB folder** to select the root of the external USB drive. The application does not mount, eject, or format either drive.
4. Review the **Internal storage folder** and **External USB folder** values. They normally remain `02_USER` and `03_USB_DRIVE`; change them only if your S-4 project paths use different storage-folder names. Both values must be a single folder name, not a path.

### Move samples to USB
1. Open the **Transfer samples** tab. Select a destination folder below the USB root, then scan the S-4 sample tree. Only `.wav` and `.flac` files are shown; `__MACOSX` metadata folders are ignored.
2. Select individual files or folders. Selecting a folder includes its supported-audio descendants. Use the arrow controls to fold or unfold folders without changing their selections.
3. Create and review the transfer plan. It shows the source-to-destination mappings, collisions, transfer total, and every affected project reference. Resolve each collision before approving the plan.
4. Run **Copy and verify**. SSM copies each file to a temporary USB location, verifies its SHA-256 hash, then commits it to the final destination. It updates project references only after all copies have verified successfully.
5. Run **Update project references** to rewrite matching DISC `library_sample_path`, POLY `sample_path`, and TAPE `sample_path` entries. Changed `project.json` files are backed up locally on your computer before being replaced atomically.
6. After copying and project updates have succeeded, review the eligible source files and use **Delete listed sources** if you want to remove them from the S-4. This is never automatic. Leave **Remove empty folders** enabled to recursively remove empty folders below `SAMPLES`; the `SAMPLES` root itself is always retained.

### Remove unused samples
1. Open the **Unused samples** tab. A valid S-4 root is required because SSM scans its projects to determine which samples are in use. The USB root is optional: without it, only internal `SAMPLES` storage is reviewed.
2. Run a scan. SSM checks every S-4 project for DISC, POLY, and TAPE references, then lists unused `.wav` and `.flac` files in separate internal and USB trees. The review is temporary and is cleared when you switch workflows or start another scan.
3. Fold or unfold folders as needed, select files or folders, or use the select/deselect-all controls for each storage location.
4. Select **Delete selected unused samples** to delete the chosen files. SSM rescans project references immediately before deletion and skips a file if it has become referenced. Keep **Remove empty folders** enabled to remove only safely empty folders below the applicable storage root.

### Saved transfer plans
Transfer plans are saved locally so an interrupted or failed transfer can be reopened and inspected. The **Saved plans** list lets you reopen a plan or remove its saved record; removing a plan record keeps its local project backups.

---

## Development & Building from Source

### Prerequisites
* Node.js (LTS)
* Rust & Cargo
* Tauri v2 System Prerequisites (on Ubuntu/Debian: `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`, `libssl-dev`)

### Local Setup
```bash
# Clone the repository
git clone <your-repo-url>
cd S4SampleManager

# Install frontend dependencies
npm install

# Run in development mode
npm run tauri dev

# Build production installer for your current OS
npm run tauri build
```

---

## Contributing
Contributions, bug reports, and firmware compatibility notes (such as S-4 OS 2.x updates) are welcome! Please open an issue or submit a pull request.

*(Note: When contributing test fixtures, please use original or public-domain audio files—do not upload factory Torso S-4 samples or proprietary assets.)*

---

## License
Distributed under the **MIT License**. See `LICENSE` for more information.

This software is provided **"as is"**, without warranty of any kind. Always keep independent backups of your projects and audio files.
