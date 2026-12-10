# Signing, and why updates ask for Accessibility again

## The problem, with the evidence

macOS stores a permission (Accessibility, Screen Recording, ...) against the program's *code identity*: the "designated requirement" of its signature. Our builds are signed **ad hoc** (`codesign --sign -`), and for an ad-hoc signature that requirement is `cdhash H"<hash of this exact build>"`. So every rebuild or update is a different app to macOS. The old entry stays listed and switched on in System Settings, but it no longer matches, and `AXIsProcessTrusted()` is false for ever. Turning the entry off and on, or removing it with − and adding it again, writes a fresh entry.

Seen on the owner's Mac (unified log, subsystem `com.apple.TCC`):

- The permission belongs to `com.blankr.app.panel` (the helper "blankr. panel", which has its own bundle id; the editor is `com.blankr.app`).
- `Failed to match existing code requirement for subject com.blankr.app.panel and service kTCCServiceAccessibility`, with the stored requirement `cdhash H"9cdd699e..." or H"57f0dadc..."` while the installed build is `H"00c1b2a9..." or H"dcc5687e..."`.
- The installed helper asked macOS with the prompt option (`TCCAccessRequest`) five times in one day, because every paste, every Cleaning Mode start and every switch called `AXIsProcessTrustedWithOptions(prompt: true)`.

The program now records the identity it was last trusted under and the identity it asked macOS about (see "Permissions" in [architecture.md](architecture.md)), so it can say "macOS sees this update as a new app". Signing every build with one certificate removes the cause.

## Stable signing (the fix)

A code signing certificate that is the same for every build gives the requirement

    identifier "com.blankr.app.panel" and certificate leaf = H"<certificate hash>"

which does not change when the program does. Checked on this Mac with a throwaway app and a throwaway keychain (both deleted): two different executables signed with one self-signed certificate had the identical requirement, and the requirement from the first still verified the second. (Whether macOS's permission database then keeps a grant across such builds was **not** tested here, because that means granting a permission by hand; it is the documented behaviour, and `scripts/test-macos-permissions.sh` on a GitHub machine can check it.)

A self-signed certificate does **not** make Gatekeeper trust the download (that needs a Developer ID certificate and notarisation, see [releasing.md](releasing.md)); people still open the app the way they do today. It only gives permission continuity.

One certificate, `blankr. code signing`, signs blankr. and buddi (their different identifiers keep them separate apps). It was made on the owner's Mac with `scripts/make-signing-identity.sh ~/blankr-signing --import`.

### Where the key is

- `~/blankr-signing/` on the owner's Mac: `blankr-signing.p12` and `blankr-signing.password`.
- That Mac's login keychain (for local builds).
- The secrets `MACOS_SIGNING_P12` and `MACOS_SIGNING_PASSWORD` of both GitHub repositories. Secrets cannot be read back.

**Back up the folder** somewhere safe and off that Mac, and never commit it. Signing with a different key is a new app to macOS again. Do not run the script a second time to "get it back": it makes a different key.

On another Mac, import the backup: `security import blankr-signing.p12 -k ~/Library/Keychains/login.keychain-db -P "$(cat blankr-signing.password)" -T /usr/bin/codesign`.

### Local builds

    BLANKR_SIGN_IDENTITY="blankr. code signing" scripts/build-macos.sh

The script prints the identity macOS will remember. Without the variable it signs ad hoc and says so. Use it for every build installed over the real app. Check: `codesign -dr - "dist/blankr.app/Contents/Library/LoginItems/blankr. panel.app"` shows `identifier ... and certificate leaf = H"..."`, not `cdhash`.

`security find-identity -p codesigning` lists the certificate as `CSSMERR_TP_NOT_TRUSTED` (and not at all with `-v`). That is expected for a self-signed certificate: `codesign` signs with it all the same, with no dialog. Do not add trust settings for it.

### CI

`.github/actions/macos-signing` puts the secrets into a temporary keychain and sets `BLANKR_SIGN_IDENTITY` and `BLANKR_SIGN_KEYCHAIN`. `ci.yml` runs it just before the universal build, which `release.yml` publishes (it passes the secrets on), and deletes the keychain afterwards. Without the secrets it warns and the build is ad hoc. Test builds (`BLANKR_BUNDLE_ID=com.blankr.test`, `devices.yml`) stay ad hoc. `scripts/verify-release-macos.sh` prints the published requirement and warns if it is not tied to a certificate.

### What people see

- **First update after this change:** the stored requirement is still the old cdhash, so it does not match. People turn "blankr. panel" off and on again in Accessibility once (the panel says so, in plain words, with a button that opens the page). Nobody can avoid this one time.
- **Every update after that:** the permission stays.
- **Fresh installs:** one request, once.
- If the key is ever lost or replaced: the same one-time step again.

### Ad hoc, with a requirement that names only the id (not on by default)

`BLANKR_ADHOC_STABLE_DR=1 scripts/build-macos.sh` signs ad hoc with `-r='designated => identifier "com.blankr.app.panel"'`. `codesign` accepts it and verifies it. It is off because (1) macOS's reaction was not testable without granting a permission by hand, and (2) it is weaker: any ad-hoc program that calls itself `com.blankr.app.panel` would match the grant. A certificate pins the key and does not have that weakness.

## The panel's bundle id

The helper is already `com.blankr.app.panel` (`BUNDLE_ID.panel` in `build-macos.sh`), separate from the editor's `com.blankr.app`, so no change is needed. The panel reads and writes the shared preferences domain `com.blankr.app` as a suite, which keeps editor and panel preferences together; the permission bookkeeping uses keys `permissions.accessibility.asked` and `permissions.accessibility.granted` there, written only by the panel.

## Windows

Windows has no such permission. Its equivalent trouble (programs started as administrator cannot be typed into, closed or hooked by a normal program) is explained in the panel; see "Permissions" in [architecture.md](architecture.md).
