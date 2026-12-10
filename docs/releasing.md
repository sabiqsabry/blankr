# Releasing

Visitors download from GitHub Releases; the website links straight to the files. Pushing a version tag does the whole release.

## Steps

1. Set the new version in the root `Cargo.toml` (`[workspace.package] version`) and run `scripts/cargo.sh check` so `Cargo.lock` follows.
2. On macOS, raise the default build number in `scripts/build-macos.sh`.
3. If dependencies changed, run `scripts/third-party-notices.py`.
4. Write `docs/release-notes/vX.Y.Z.md`: what changed, downloads, install steps, limitations. The release fails without it.
5. Commit to `main`, push, and wait for **CI** and **Real recording** to pass. The second records with real permissions and a real (virtual) microphone, which the first only pretends.
6. Tag that commit and push the tag:

   ```bash
   git tag vX.Y.Z && git push origin vX.Y.Z
   ```

7. Watch the **Release** workflow. It builds and tests both systems, publishes the release, then **Verify release** downloads the published files and installs and starts them on an Apple silicon Mac, an Intel Mac, Windows x64 and Windows on Arm.

If a release is wrong, fix it and release the next patch version; do not replace files under an existing version. Once the new one passes **Verify release**, remove the faulty release from GitHub and keep its tag.

## Versions and names

Versions are `MAJOR.MINOR.PATCH`; tags add a `v`; release titles are `blankr. X.Y.Z`. File names say the system and processor:

| File | For |
|---|---|
| `blankr-macOS-universal.dmg` | macOS 13+, Apple silicon and Intel |
| `blankr-Windows-x64-Setup.exe` | Windows installer, x64 |
| `blankr-Windows-x64-portable.zip` | Windows without installing, x64 |
| the same three with the version, `blankr-X.Y.Z-…` | keeping a particular version |
| `blankr-macOS.dmg` | the universal image under the pre-2.0 name, for old links |
| `SHA256SUMS.txt` | checksums |

## Website links

These always serve the newest release, so the website never changes:

```
https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-macOS-universal.dmg
https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-Windows-x64-Setup.exe
https://github.com/sabiqsabry/blankr/releases/latest/download/blankr-Windows-x64-portable.zip
```

**Never rename the files without a version in their name.** Links outside this repository depend on them.

## Shared changes

If the panel or shared code changed, buddi must get it too: after releasing here, run `scripts/update-shared.sh <commit>` in its repository, test, and release buddi (its own version number, usually a patch). Editor-only changes are released here alone.

## Signing

On macOS, releases are signed with our own self-signed certificate, `blankr. code signing` (the same one for blankr. and buddi). Windows builds are not signed. Neither makes the system trust the download, so each still warns on first launch (see the README). The certificate does one thing: macOS keeps permissions such as Accessibility across updates ([signing](signing.md)).

- **Secrets.** `MACOS_SIGNING_P12` (the `.p12` file in base64) and `MACOS_SIGNING_PASSWORD`, set in both repositories. **CI** uses them for the universal app, and **Release** passes them on to it. Without them (a fork, say) the build is signed ad hoc, with a warning; **do not publish such a release**. **Verify release** warns when a download is not signed with a certificate.
- **Key backup.** The key is in `~/blankr-signing` on the owner's Mac (`blankr-signing.p12` and `blankr-signing.password`) and in that Mac's login keychain. GitHub secrets cannot be read back. Keep a copy of the folder somewhere safe and off this Mac, and never commit it.
- **First update.** People coming from an ad-hoc release must turn the app off and on again in Accessibility once; say so in that release's notes. Later updates keep the permission.
- **Changing the certificate** (lost key, leak, or a move to Developer ID): macOS sees a new app, so everyone has that one-time step again. Make the new one, replace both secrets in both repositories, and say so in the release notes.

| To remove the warning | Needs | Where it goes |
|---|---|---|
| macOS | Apple Developer Program membership, a Developer ID Application certificate, hardened runtime and notarisation | `build-macos.sh` and `ci.yml`, with secrets in GitHub |
| Windows | A code-signing certificate or a signing service | `build-windows.ps1` and `ci.yml`; SmartScreen reputation still builds up over time |

## Updating an installation

- macOS: quit blankr., then drag the new app over the old one. The next time it opens, it replaces the running menu bar panel with the new one.
- Windows: run the new installer. It asks the running app to save and close first.

Notes, history and settings are kept. There is no automatic updater.
