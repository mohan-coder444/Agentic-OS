# Upstream NSIS template

`installer.nsi` in this folder is a copy of the Tauri bundler template, changed for Nexus AI Desktop.

- Tag: `tauri-cli-v2.11.4`
- URL: https://raw.githubusercontent.com/tauri-apps/tauri/tauri-cli-v2.11.4/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi
- SHA-256 of the upstream bytes (LF line endings, 32007 bytes): `20f4ecc730defb71f1342eaeaec4021df13be3d843abba0effe88ea5835fa079`

The first commit of `installer.nsi` is that copy, byte for byte. `git diff <that commit> -- rust/stage7/nsis/installer.nsi` shows every local change.

The bundler supplies `utils.nsh`, `FileAssociation.nsh` and the language files itself, so they are not copied here. Re-check this file when the pinned Tauri CLI changes.
