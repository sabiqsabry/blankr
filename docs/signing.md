# Signing, and why updates ask for Accessibility again

## The problem, with the evidence

macOS stores a permission (Accessibility, Screen Recording, ...) against the program's *code identity*: the "designated requirement" of its signature. Our builds are signed **ad hoc** (`codesign --sign -`), and for an ad-hoc signature that requirement is `cdhash H"<hash of this exact build>"`. So every rebuild or update is a different app to macOS. The old entry stays listed and switched on in System Settings, but it no longer matches, and `AXIsProcessTrusted()` is false for ever. Turning the entry off and on, or removing it with − and adding it again, writes a fresh entry.

Seen on the owner's Mac (unified log, subsystem `com.apple.TCC`):

- Up to 2.2.0 the permission belonged to `com.blankr.app.panel` (the helper "blankr. panel", which had its own bundle id). It now belongs to `com.blankr.app`; see "Permissions" in [architecture.md](architecture.md).
- `Failed to match existing code requirement for subject com.blankr.app.panel and service kTCCServiceAccessibility`, with the stored requirement `cdhash H"9cdd699e..." or H"57f0dadc..."` while the installed build is `H"00c1b2a9..." or H"dcc5687e..."`.
- The installed helper asked macOS with the prompt option (`TCCAccessRequest`) five times in one day, because every paste, every Cleaning Mode start and every switch called `AXIsProcessTrustedWithOptions(prompt: true)`.

The program now records the identity it was last trusted under and the identity it asked macOS about (see "Permissions" in [architecture.md](architecture.md)), so it can say "macOS sees this update as a new app". Signing every build with one certificate removes the cause.

## Stable signing (the fix)

A code signing certificate that is the same for every build gives the requirement

    identifier "com.blankr.app" and certificate leaf = H"<certificate hash>"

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

The script prints the identity macOS will remember. Without the variable it signs ad hoc and says so. Use it for every build installed over the real app. Check: `codesign -dr - dist/blankr.app/Contents/Helpers/blankr.app` shows `identifier ... and certificate leaf = H"..."`, not `cdhash`.

`security find-identity -p codesigning` lists the certificate as `CSSMERR_TP_NOT_TRUSTED` (and not at all with `-v`). That is expected for a self-signed certificate: `codesign` signs with it all the same, with no dialog. Do not add trust settings for it.

### CI

`.github/actions/macos-signing` puts the secrets into a temporary keychain and sets `BLANKR_SIGN_IDENTITY` and `BLANKR_SIGN_KEYCHAIN`. `ci.yml` runs it just before the universal build, which `release.yml` publishes (it passes the secrets on), and deletes the keychain afterwards. Without the secrets it warns and the build is ad hoc. Test builds (`BLANKR_BUNDLE_ID=com.blankr.test`, `devices.yml`) stay ad hoc. `scripts/verify-release-macos.sh` prints the published requirement and warns if it is not tied to a certificate.

### What people see

- **First update from 2.2.0 or earlier:** Accessibility was granted to "blankr. panel". The panel is now "blankr.", so people allow "blankr." once; the old "blankr. panel" entry does nothing and can be removed with − (**Fix Permission** removes it too). Screen Recording, Full Disk Access and Microphone were already filed under the app and stay, if the app was signed with the certificate when they were granted.
- **An entry that is on and does not match** (an older ad-hoc build, version 1): **Fix Permission** in the panel's settings, or remove it with − and add it again.
- **Every update after that:** the permission stays.
- **Fresh installs:** one request, once.
- If the key is ever lost or replaced: the same one-time step again.

### Ad hoc, with a requirement that names only the id (not on by default)

`BLANKR_ADHOC_STABLE_DR=1 scripts/build-macos.sh` signs ad hoc with a requirement that names only each bundle's identifier. `codesign` accepts it and verifies it. It is off because (1) macOS's reaction was not testable without granting a permission by hand, and (2) it is weaker: any ad-hoc program that calls itself `com.blankr.app` would match the grant. A certificate pins the key and does not have that weakness.

## The panel's bundle id

The panel's bundle id is the app's, `com.blankr.app`, so that macOS keeps one entry for each permission (see "Permissions" in [architecture.md](architecture.md)). `com.blankr.app.panel` is left to the login item, which asks for nothing. The preferences domain is `com.blankr.app` as before, and notes, history and settings stay where they are.

## Windows

Windows has no such permission. Its equivalent trouble (programs started as administrator cannot be typed into, closed or hooked by a normal program) is explained in the panel; see "Permissions" in [architecture.md](architecture.md).
