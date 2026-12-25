# smb 0.13.0, patched for FileStar

A copy of the `smb` crate (https://github.com/afiffon/smb-rs, MIT) with one change,
used through `[patch.crates-io]` in `src-tauri/Cargo.toml`:

- `src/session/setup.rs`, `complete_authentication`: a successful session setup
  whose final SPNEGO token has no mechListMIC (the macOS SMB server sends none)
  is accepted when a session key exists. The reply has already been verified to
  be signed with that key. Upstream refuses it with "SMB session setup succeeded
  before SSPI authentication completed."

Drop this copy once upstream accepts such servers.
