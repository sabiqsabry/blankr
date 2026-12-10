#!/usr/bin/env bash
# Makes the self-signed code signing certificate that keeps macOS permissions (Accessibility)
# across updates. Run it ONCE, by the owner, on the owner's Mac. Nothing runs it for you:
# the build only uses a certificate when BLANKR_SIGN_IDENTITY is set. See docs/signing.md.
#
#   scripts/make-signing-identity.sh <output folder> [--import]
#
# Writes <output folder>/blankr-signing.p12 (private key + certificate, password in
# blankr-signing.password) and prints the certificate's SHA-1, which is what the code
# requirement names. With --import it also puts the identity into the LOGIN keychain so
# local builds can use it (macOS may ask for your password). Keep the .p12: whoever signs
# the next release needs the SAME key, or permissions are lost once more.
set -euo pipefail
OUT="${1:?usage: make-signing-identity.sh <output folder> [--import]}"
mkdir -p "$OUT"
cd "$OUT"
NAME="blankr. code signing"
[[ -e blankr-signing.p12 ]] && { echo "blankr-signing.p12 already exists here; refusing to replace it" >&2; exit 1; }

cat > cert.cnf <<'CNF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = blankr. code signing
[ext]
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
basicConstraints = critical, CA:false
CNF
openssl req -x509 -newkey rsa:2048 -nodes -keyout key.pem -out cert.pem -days 7300 -config cert.cnf
openssl rand -base64 18 > blankr-signing.password
# The older algorithms are the ones macOS's `security import` reads.
openssl pkcs12 -export -inkey key.pem -in cert.pem -out blankr-signing.p12 -name "$NAME" \
  -passout "file:blankr-signing.password" -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
HASH="$(openssl x509 -in cert.pem -outform der | shasum -a 1 | cut -d' ' -f1)"
rm -f key.pem cert.cnf
chmod 600 blankr-signing.p12 blankr-signing.password

if [[ ${2:-} == --import ]]; then
  security import blankr-signing.p12 -k "$HOME/Library/Keychains/login.keychain-db" \
    -P "$(cat blankr-signing.password)" -T /usr/bin/codesign
fi
echo
echo "Certificate SHA-1: $HASH"
echo "Sign with:  BLANKR_SIGN_IDENTITY=\"$NAME\" scripts/build-macos.sh"
echo "For CI:     base64 -i blankr-signing.p12 | pbcopy   (secret MACOS_SIGNING_P12; password in the .password file)"
echo "Delete cert.pem when done; the .p12 and its password are the only copies of the key."
