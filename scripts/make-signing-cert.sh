#!/usr/bin/env bash
# Create a local, self-signed code-signing identity for development builds.
#
# macOS ties Screen Recording / Accessibility / Microphone permissions to an
# app's signature. Ad-hoc signatures change on every build, so permissions
# stop applying after each rebuild. Signing with this stable identity keeps
# them. It is only trusted on this Mac and is not for distribution.
#
# Remove it any time with:
#   security delete-identity -c "Open Skydive Local Signing"
#
# With "Open Skydive Test Signing" as its argument: the one for OPEN_SKYDIVE_TEST=mini (bundle-macos.sh). Any program here
# can sign with it, so an app with it gets no permission on this Mac.
set -euo pipefail
NAME="${1:-Open Skydive Local Signing}"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-certificate -c "$NAME" "$KEYCHAIN" >/dev/null 2>&1; then
  echo "$NAME already exists"
  exit 0
fi

case "$NAME" in *[[:cntrl:]]*) echo "The name has a line break in it: give it on one line." >&2; exit 1 ;; esac

TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT
failed() { echo "openssl could not make the certificate:" >&2; cat "$TMP/err" >&2; exit 1; }
cat > "$TMP/req.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
basicConstraints = critical, CA:false
CNF
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
  -keyout "$TMP/key.pem" -out "$TMP/cert.pem" -config "$TMP/req.cnf" 2>"$TMP/err" || failed
/usr/bin/openssl pkcs12 -export -inkey "$TMP/key.pem" -in "$TMP/cert.pem" \
  -name "$NAME" -out "$TMP/id.p12" -passout pass:open-skydive 2>"$TMP/err" || failed
security import "$TMP/id.p12" -k "$KEYCHAIN" -P open-skydive -T /usr/bin/codesign >/dev/null
echo "Created $NAME"
