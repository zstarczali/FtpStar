<p align="center"><img src="assets/icon.svg" width="200" height="200" alt="FileStar"></p>

# FileStar

<!-- badges:start -->
<p align="center">
  <a href="https://www.c64va.pro/filestar.html"><img src="https://img.shields.io/badge/website-c64va.pro-e05d44?style=flat" alt="Website"></a>
  <a href="https://github.com/zstarczali/FtpStar/blob/main/package.json"><img src="https://img.shields.io/github/package-json/v/zstarczali/FtpStar/main?label=version&color=4c1" alt="Version"></a>
  <a href="https://github.com/zstarczali/FtpStar/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/zstarczali/FtpStar/build.yml?branch=main&label=build" alt="Build"></a>
  <a href="https://github.com/zstarczali/FtpStar/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <a href="https://www.c64va.pro/register/donate.php"><img src="https://img.shields.io/badge/donate-PayPal-00457C?logo=paypal&logoColor=white" alt="Donate"></a>
</p>
<p align="center">
  <a href="https://v2.tauri.app/"><img src="https://img.shields.io/badge/Tauri-2-24C8D8?logo=tauri&logoColor=white" alt="Tauri 2"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-backend-B7410E?logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://www.c64va.pro/filestar.html"><img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-555" alt="Platforms"></a>
  <a href="https://github.com/zstarczali/FtpStar/commits/main"><img src="https://img.shields.io/github/last-commit/zstarczali/FtpStar/main" alt="Last commit"></a>
  <a href="https://github.com/zstarczali/FtpStar/graphs/commit-activity"><img src="https://img.shields.io/github/commit-activity/m/zstarczali/FtpStar" alt="Commit activity"></a>
  <a href="https://github.com/zstarczali/FtpStar/issues"><img src="https://img.shields.io/github/issues/zstarczali/FtpStar" alt="Issues"></a>
  <a href="https://github.com/zstarczali/FtpStar/stargazers"><img src="https://img.shields.io/github/stars/zstarczali/FtpStar?style=flat" alt="Stars"></a>
</p>
<p align="center">
  <a href="https://github.com/zstarczali/FtpStar#readme"><img src="https://img.shields.io/badge/English-ddd" alt="English"></a>
  <a href="https://github.com/zstarczali/FtpStar#readme"><img src="https://img.shields.io/badge/Magyar-ddd" alt="Magyar"></a>
  <a href="https://github.com/zstarczali/GitStar"><img src="https://img.shields.io/badge/sibling-GitStar-8a2be2" alt="GitStar"></a>
  <a href="https://github.com/zstarczali/DiffStar"><img src="https://img.shields.io/badge/sibling-DiffStar-8a2be2" alt="DiffStar"></a>
</p>
<!-- badges:end -->

A two-pane file transfer client for **FTP, FTPS, SFTP, SMB (Windows shares, Samba), Amazon S3 (and S3-compatible storage), Microsoft OneDrive and Google Drive**, built with Tauri 2 and Rust. A sibling of [GitStar](https://github.com/zstarczali/GitStar): the same look, the same themes.

Current version **1.0.0** · **[Website and downloads](https://www.c64va.pro/filestar.html)** · [Installation guide](readme.txt) · [What's new](whatsnew.txt)

Windows x64 and ARM64, macOS (Apple Silicon and Intel), Linux (AppImage, .deb, .rpm). MIT-licensed.

FileStar was called FtpStar up to version 0.9.8; this repository and the settings folder keep the old name.

## Features

- **Protocols**
  - FTP, FTPS with explicit TLS (AUTH TLS) and implicit TLS (port 990), passive or active mode. The data connection resumes the control connection's TLS session, which FileZilla Server and vsftpd require.
  - SFTP (SSH) in pure Rust (russh): private keys (ed25519, ECDSA, RSA, with passphrase), the default keys in `~/.ssh`, password as a fallback. The first connection shows the server's key fingerprint for confirmation; a changed key is refused.
  - Amazon S3, plus Cloudflare R2, MinIO, Wasabi, Backblaze B2, DigitalOcean Spaces… through a custom endpoint and path-style addressing.
  - SMB 2 / 3 (Windows shares, Samba, NAS) in pure Rust ([smb-rs](https://github.com/afiffon/smb-rs)): **Search the network** finds servers through Bonjour (Macs, Samba, NAS) and WS-Discovery (Windows); the root lists the server's shares; user name and password, `DOMAIN\name`, or guest access. Signing and encryption are supported; SMB 1 is not.
  - Microsoft OneDrive through Microsoft Graph with device-code sign-in; large files go up in 5 MiB pieces of an upload session.
  - Google Drive (My Drive) through the Drive API with browser sign-in (OAuth with PKCE); uploads are resumable, 8 MiB at a time. Google Docs, Sheets, Slides and Drawings download as .docx, .xlsx, .pptx and .png; deleted items go to the Drive bin.
  - **ZX Spectrum Next** (the real machine) over its own Wi-Fi: the right pane is the Next's SD card, with list, upload, download, new folder, rename and delete. The Next calls FileStar with the `.sync5` dot command, which FileStar can write to the SD card. See [ZX Spectrum Next setup](#zx-spectrum-next-setup).
  - ZX Spectrum Next SD card images (the `zxnext.sd` of CSpect, or ZEsarUX) through the bundled [hdfmonkey](https://codeberg.org/chwe/hdfmonkey) (a separate GPL-3.0 program, source in [src-tauri/hdfmonkey](src-tauri/hdfmonkey)): list, upload, download, new folder, delete and rename.
  - **Commodore Ultimate** family (Ultimate 64, Ultimate II+ / II+L, Commodore 64 Ultimate) over the network: the files go over the device's FTP server, and the context menu runs a PRG, starts a CRT, plays a SID or MOD, mounts a D64/G64/D71/G71/D81 on drive A or B, ejects a disk, resets the C64 or reboots the Ultimate through its REST API (firmware 3.11+, with the optional network password). A local file can be run or mounted directly, without uploading it first.
  - **Agon Light 2 / Console8** over its USB cable (the VDP's CH340 serial port, 115200 baud). With the VDP's console mode the right pane is a real folder view: FileStar types MOS commands (`cd`, `dir -l`, `mkdir`, `delete`, `rename`) and reads their answers. Uploads go as one YMODEM-1K batch to a receiver it starts in the current folder (`recv`, or envenomator's `ymodem -r`; VDP 2.16+). Downloads go through `ymodem -s` when envenomator's ymodem is installed. Without console mode the Agon is a send-only target. A Console window shows the Agon's text. See [Agon setup](#agon-setup).
  - Commodore disk images (`.d64`, `.d71`, `.d81`), read and written directly: open one like a folder in the local pane or as its own tab, copy files to and from it, delete and rename, see the free blocks, create empty images. A **PETSCII directory editor** draws the directory as a C64 lists it (pixel exact, with the [BESCII](https://codeberg.org/Dmian/font-bescii) font) for directory art, reordering, renaming, file types and the disk name / ID.
  - Amiga disk images (`.adf`, 880 KB DD and 1.76 MB HD, OFS and FFS), read and written directly, with folders: open one like a folder in the local pane or as its own tab, copy files and folders to and from it, new folder, delete, rename and move, see the free blocks, create empty images. Disks with a directory cache are read-only; disks without an AmigaDOS file system (games with their own loader) cannot be opened.
  - Amiga hard disk images (`.hdf`, and `.vhd` of fixed or dynamic size), with a partition table (RDB) or as a plain hardfile: the partitions are folders (`DH0`, `DH1`…). OFS and FFS partitions are read and written in place, PFS3 and SFS partitions are read-only. New, empty images (4–2000 MB, one FFS partition) can be created.
  - Changing disks: in the tab of a disk image, double-click another image in the left pane to put it in the right one, so one site is enough for a whole folder of disks.
  - Archives (`.zip`, `.7z`, `.tar`, `.tar.gz`, `.lha`, `.lzh`) and images (`.iso`: ISO 9660 with Rock Ridge / Joliet; `.img`: FAT, Amiga or CD contents) open like a folder in the local panes, read-only: copy files out of them, also straight into a disk image, or extract the whole archive.
- **Two panes**: local files on the left, the server on the right, a tab for every connection (with a colour per site).
- **Views**: details, small icons or large icons per pane, with **image thumbnails** (also for files on the server).
- **Transfer queue**: parallel transfers per connection, progress, speed and time left, stop, retry failed. While the queue is hidden, the status bar shows the overall progress. Folders are transferred with everything in them.
- **Cut, copy and paste** (Ctrl+X / C / V) in both panes: copy or move within a side, upload or download between the sides, server to server between tabs. Files copied in FileStar can be pasted in Explorer / Finder and the other way round.
- **Drag and drop** between the panes or onto a folder, and from Explorer / Finder onto the remote pane.
- **Properties** (right-click or Alt+Enter): size with folder totals, date, permissions, URL and an image preview.
- **When the target exists**: ask, overwrite, skip, or only newer files.
- **Copy only the new files** from one side to the other, with subfolders (optionally the newer ones too); a dialog lists what will be copied first.
- **Compare**: highlights files that exist only on one side, differ, or are newer; one click selects them for transfer.
- **Double-click opens a file**; a remote file opens from a temporary copy and is uploaded again whenever it is saved.
- **Site Manager** with folders, search, duplicate, notes, start folders; **Quick connect**.
- Total Commander style keys: Tab, Enter, Backspace, Space/Insert, F2, F5, F7, Del, Ctrl+A, Ctrl+R; typing jumps to a name.
- Themes from GitStar (dark, light, AI neon, retro, modern glass), Hungarian and English UI, zoom.
- **Self-update** from the website; closing a tab asks first.

## OneDrive setup (one time)

OneDrive sign-in needs an Azure app registration (free):

1. [portal.azure.com](https://portal.azure.com) → **App registrations** → **New registration**. Supported account types: *any organizational directory and personal Microsoft accounts*.
2. **Authentication** → **Allow public client flows** = **Yes**.
3. **API permissions**: `Files.ReadWrite.All`, `offline_access`, `User.Read` (Microsoft Graph, delegated).
4. Copy the **Application (client) ID** into FileStar → Settings → Cloud.

Then create a OneDrive site in the Site Manager and press **Sign in with a Microsoft account**.

## Google Drive setup (one time)

Google Drive sign-in needs your own OAuth client (free):

1. [console.cloud.google.com](https://console.cloud.google.com) → create a project → **APIs & Services** → **Enable APIs** → **Google Drive API**.
2. **OAuth consent screen**: External; add your own Google account as a test user. (While the app is in *Testing* status, Google expires the sign-in after 7 days; publish it *In production* to keep it.)
3. **Credentials** → **Create credentials** → **OAuth client ID**, application type **Desktop app**.
4. Copy the **Client ID** and **Client secret** into a Google Drive site in the Site Manager and press **Sign in with a Google account**. The browser opens Google's page and hands the sign-in back to FileStar on `127.0.0.1`.

## ZX Spectrum Next setup

1. The Next needs its Wi-Fi module (ESP), connected to your network with the Wi-Fi setup of NextZXOS.
2. Once: put the Next's SD card in the computer. In the Site Manager, **New** → *ZX Spectrum Next (Wi-Fi)*, then **Save .sync5 to the SD card…** and pick the card's root.
3. Press **Connect**. FileStar waits for the Next and shows what to type on it: `.sync5 <this computer's address>`. The Next remembers the address, so later `.sync5` is enough.

Notes:
- FileStar listens on TCP port 2048 while the tab waits or is connected; the firewall must let it in. Only one program can wait for the Next at a time.
- After BREAK on the Next, or a lost connection, type `.sync5` again: the tab goes on. Disconnecting in FileStar sends the Next back to BASIC.
- The connection has no encryption and no password: use it only on your own network.
- `.sync5` does not send file dates, so *only newer files* cannot compare them.
- `.sync5` (5.9.20) comes from [ZX-Next-Unite](https://github.com/jclauzel/ZX-Next-Unite) by Julien Clauzel (MIT), based on Jari Komppa's NextSync (public domain): see [src-tauri/next/README.txt](src-tauri/next/README.txt).
- Test with a real Next: `cargo test --test next_live -- --ignored --nocapture`.

## Agon setup

1. The Agon needs VDP firmware 2.16 or later (for receiving YMODEM).
2. Put the Agon's SD card in the computer. In the Agon site's settings, **Save the programs to the SD card…** writes `bin/recv.bin` (uploads) and `bin/sendhex.bin` (downloads), and with its tick box adds `VDU 23 0 254 1` to `autoexec.txt` (once). The programs come from LZ80N-Agon's `tools` folder. envenomator's [agon-ymodem](https://github.com/envenomator/agon-ymodem) works too (`ymodem -r`, and `ymodem -s` for downloads).
3. Connect the USB-C socket of the Agon's VDP (CH340, 115200 baud) to the computer.
4. Switch the VDP's console mode on: type `VDU 23 0 254 1` at the Agon's prompt (`SET Console 1` on MOS 3). The VDP forgets it when it resets, so put the line in `autoexec.txt` too.
5. Site Manager → **New** → *Agon Light 2 / Console8 (USB serial)*: pick the serial port (empty = the only CH340 / usbserial port), the start folder, and the receiver command (`recv`). Tick *Console mode*; tick the ymodem option only if you download with `ymodem -s` instead of `sendhex`.
6. Connect while the Agon waits at its prompt (no program running). The right pane lists the Agon's folders (`dir -l`). Double-click, `..` and the path bar change folders. F7, F2 and Del become `mkdir`, `rename` and `delete`; a folder is emptied first. Dropped files go as one batch to the receiver, started in the folder shown. The **Console** button shows the Agon's text and sends command lines.

Without console mode the Agon only receives. Start the receiver in the target folder before sending; the right pane shows only what was sent in the session.

Notes:
- Opening the port may reset the VDP; its boot messages appear in the console. So the port stays open until you disconnect.
- FileStar does not open the port while another program has it open (checked with `lsof` on macOS and Linux).
- A batch must fit in the VDP's memory (a few MB).
- Names with spaces, `*` or `?` cannot be given to MOS commands.
- On Linux the user must be in the `dialout` group.

## Where the data is

`settings.json`, `sites.json` and `known_hosts.json` are in the app's configuration folder (About → Settings folder). Saved passwords and keys are stored in `sites.json` on this computer; leave the password empty to be asked when connecting.

## Building

Requirements: Rust (stable), Node.js, a C compiler (for hdfmonkey), and the [Tauri 2 prerequisites](https://tauri.app/start/prerequisites/).

```
npm install
npm run dev      # development
npm run build    # installers in src-tauri/target/release/bundle
```

Tests: `cargo test` in `src-tauri`; `cargo test -- --ignored` also runs the FTP, FTPS and SFTP tests against the public test server test.rebex.net.

## Releases

GitHub Actions, started by hand:

1. **Build installers** (`.github/workflows/build.yml`) builds every platform; the installers are the run's artifacts.
2. **Publish** (`.github/workflows/publish.yml`) takes a successful build's run ID and uploads the installers and the installation guide to the download folder over FTPS (needs the `FTP_PASSWORD` secret). The app's self-update reads that folder.

## Feedback

Bug reports and ideas are welcome in [Issues](https://github.com/zstarczali/FtpStar/issues).

## License

MIT License, © 2026 Zsolt Tarczali. See [LICENSE](LICENSE). The `.sync5` program for the Next is under the MIT license ([README](src-tauri/next/README.txt)). The bundled hdfmonkey is a separate program under GPL-3.0 ([COPYING](src-tauri/hdfmonkey/COPYING), [changes](src-tauri/hdfmonkey/README.filestar.txt)). Download the installers from the [website](https://www.c64va.pro/filestar.html).
