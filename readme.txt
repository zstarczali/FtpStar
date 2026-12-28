FileStar Installation Guide
==========================

Version 1.0.0
-------------
On macOS the self-update installs the new version and restarts
FileStar, instead of only opening the downloaded .dmg.

A two-pane FTP, FTPS, SFTP, SMB (Windows shares, Samba), Amazon S3
(and S3-compatible), Microsoft OneDrive and Google Drive client with a
transfer queue, folder compare and remote editing. A sibling of GitStar.

New in 0.4.3: "New only" also lists and copies the folders missing on
the target, empty ones too.

Since 0.4.2: OneDrive sign-in also works with an Azure app registered
for personal Microsoft accounts only.

Since 0.4.1: in "New only" you can untick the files you do not want
to copy, and the dialog remembers its options.

Since 0.4.0: "New only" (toolbar or right-click) copies only the
files missing on the other side, with subfolders, after showing what it
will copy. While the transfer panel is closed, the status bar shows the
progress; the panel no longer opens by itself.

Since 0.3.0: cut, copy and paste (Ctrl+X / Ctrl+C / Ctrl+V or
right-click) in both panes, and Properties (right-click or Alt+Enter)
with sizes, dates, permissions, folder totals and an image preview.

Since 0.2.0: every pane can show details, small icons or large icons
(the buttons next to the filter, or right-click); in the icon views
images are shown as thumbnails, also on the server.

Since 0.1.1: Settings > General > Network timeout (5-600 seconds) for
connecting and for a stalled transfer; raise it for a slow server.
Large S3 transfers are no longer cut off after 60 seconds.

The main-window "Buy me a coffee" button appears after 10 minutes of
foreground use. The timer pauses while the window is unfocused or hidden
and resets each time FileStar starts. The button is also available in the
About dialog at any time.

See whatsnew.txt for the release history.

Download
--------
On the GitHub Actions page for a successful "Build installers" run,
download the ZIP for your platform from Artifacts and extract it.

Windows x64 and ARM64
---------------------
1. Open Settings > System > About and check System type.
2. For an x64 processor, choose the NSIS .exe from the
   FileStar-x86_64-pc-windows-msvc artifact. For an ARM processor, choose
   the .exe from FileStar-aarch64-pc-windows-msvc.
3. Run the FileStar .exe installer. If the WebView2 Runtime is missing,
   the installer downloads it, which requires an internet connection.
   SmartScreen may warn about the unsigned installer. If you have
   verified the download source, select "More info" and then "Run anyway"
   if Windows offers that option.
4. Open FileStar from the Start menu.

macOS Apple Silicon (ARM64) and Intel (x64)
------------------------------------------
1. Open Apple menu > About This Mac and check the chip or processor.
   For an Apple M-series chip, choose the .dmg from
   FileStar-aarch64-apple-darwin. For an Intel processor, choose the .dmg
   from FileStar-x86_64-apple-darwin.
2. Open the .dmg, drag FileStar.app into Applications, and eject the disk
   image.
3. Open FileStar from Applications. If Gatekeeper blocks the app because
   the developer cannot be verified, check the download source. After
   the first launch attempt, open System Settings > Privacy & Security,
   choose "Open Anyway" if available, and confirm.
   Apple guide: https://support.apple.com/en-ie/102445
4. If macOS says that "FileStar is damaged and can't be opened", or
   "Open Anyway" does not appear, remove the quarantine flag that macOS
   puts on downloaded files. The app is not signed by Apple, so macOS
   blocks it. Run this in Terminal after copying the app to
   Applications:

     xattr -dr com.apple.quarantine /Applications/FileStar.app

   If it still does not open, clear all extended attributes:

     xattr -cr /Applications/FileStar.app

   Then open FileStar from Applications again. Repeat this after
   installing a new version, including one installed by the self-update.

Linux x64
---------
Run "uname -m" and confirm that it reports x86_64. The
FileStar-x86_64-unknown-linux-gnu artifact contains three formats.
Run the commands from the download folder and replace the example
filenames with the actual filenames.

Debian or Ubuntu (.deb)
  sudo apt update
  sudo apt install ./FileStar_amd64.deb
  Open FileStar from the application menu.

Fedora or another DNF-based distribution (.rpm)
  sudo dnf install ./FileStar.x86_64.rpm
  Open FileStar from the application menu.

AppImage
  chmod +x ./FileStar_amd64.AppImage
  ./FileStar_amd64.AppImage

  If you get a FUSE error, install your distribution's FUSE 2
  compatibility package (libfuse2 on Ubuntu 22.04 or libfuse2t64 on
  Ubuntu 24.04), or try:
  ./FileStar_amd64.AppImage --appimage-extract-and-run

First connection
----------------
Open Sites (Ctrl+S), choose New, pick the protocol and fill in the
server, user name and password (leave the password empty to be asked
when connecting), then Connect. Quick (Ctrl+Q) connects without saving.

SFTP: the first connection shows the server's key fingerprint; accept it
only if it matches the server. A changed key is refused.

FTPS: choose "FTPS (explicit)" for servers that use AUTH TLS on port 21,
or "FTPS (implicit)" for port 990.

OneDrive needs an Azure app (client) ID once: see README.md or
Settings > Cloud. Amazon S3 and S3-compatible services (R2, MinIO,
Wasabi...) take the access keys per site in the Site Manager.

ZX Spectrum Next (Wi-Fi)
------------------------
1. Once: put the Next's SD card in the computer. In the Site Manager
   choose New > ZX Spectrum Next (Wi-Fi), press "Save .sync5 to the SD
   card..." and pick the root of the card.
2. Press Connect. FileStar waits, and shows what to type on the Next:
   .sync5 and this computer's address. Later .sync5 alone is enough.

Good to know:
- Firewall: the Next calls the computer, so the firewall must let
  FileStar in (TCP port 2048). Only one program can wait for the Next at
  a time.
- Lost connection: after BREAK on the Next, or when the Wi-Fi drops, the
  tab keeps waiting; type .sync5 again. When you disconnect, FileStar
  sends the Next back to BASIC.
- Security: the connection has no encryption and no password, so use it
  only on your own network.
- Dates: .sync5 does not send file dates, so "Only newer" cannot decide.

Using it
--------
Double-click (or Enter) opens a file: a remote file is downloaded to a
temporary copy and uploaded again whenever it is saved. F5, the
Upload / Download buttons or dragging transfer the selection to the
other pane.

Cut, copy and paste work in both panes (Ctrl+X, Ctrl+C, Ctrl+V or
right-click):
- in the same pane the files are copied or moved (a copy in the same
  folder gets a "- copy" name; on a server a move is a rename),
- into the other pane they are uploaded or downloaded through the queue;
  after a cut the originals are removed once they arrived,
- into another connection's tab they go server to server, through a
  temporary folder on this computer.
Local files copied in FileStar can be pasted in Explorer / Finder, and
files copied there can be pasted into either pane. Esc cancels a cut.

Right-click > Properties (Alt+Enter) shows the name, location, type,
size (folders are counted), date, permissions and, for images, a
preview.

Update
------
FileStar looks for a new version at start (Settings > Update). The
server address is enough (https://www.c64va.pro/); the installers are
looked up in its downloads/FileStar/ folder.

Where the data is
-----------------
settings.json, sites.json and known_hosts.json are in the app's
configuration folder (About > Settings folder). Saved passwords are
stored in sites.json on this computer.

License: MIT. Copyright (c) 2026 Zsolt Tarczali. See LICENSE.
Third-party components retain their own licenses. The bundled hdfmonkey
is a separate program under GPL-3.0; its source is in the folder
src-tauri/hdfmonkey of https://github.com/zstarczali/FtpStar
The .sync5 program for the ZX Spectrum Next is part of ZX-Next-Unite by
Julien Clauzel (MIT, https://github.com/jclauzel/ZX-Next-Unite), based on
NextSync by Jari Komppa.
The PETSCII directory editor uses the characters of the BESCII font by
Damian Vila (CC0 1.0, https://codeberg.org/Dmian/font-bescii).
