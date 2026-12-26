#!/usr/bin/env bash
set -euo pipefail

# Compose rdp-use icon from preserved sources:
#   Layer 1 (base):  character.png  (GPT-generated unified Fluent 2 character)
#   Layer 2 (badge): badge.svg        (pure geometric SVG Squircle + calibrated >< mark)
# Output:
#   logo.png         (1024x1024 native-transparent RGBA PNG, #construction-grid hidden)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHROME="${CHROME:-google-chrome}"

tmp="$(mktemp /tmp/compose-rdp-use-XXXXXX.html)"
trap 'rm -f "$tmp"' EXIT

{
  cat <<EOF
<!doctype html>
<html><head><style>
html,body{margin:0;padding:0;width:1024px;height:1024px;background:transparent;overflow:hidden;position:relative;}
.layer,svg{position:absolute;inset:0;width:1024px;height:1024px;display:block;}
#construction-grid{display:none !important;}
</style></head><body>
<img class="layer" src="file://${SCRIPT_DIR}/character.png" alt="">
EOF
  cat "${SCRIPT_DIR}/badge.svg"
  printf '\n</body></html>\n'
} > "$tmp"

"$CHROME" --headless=new --disable-gpu --no-sandbox \
  --default-background-color=00000000 \
  --window-size=1024,1024 \
  --screenshot="${SCRIPT_DIR}/logo.png" \
  "file://${tmp}" 2>/dev/null

rm -f "$tmp"
echo "Composed ${SCRIPT_DIR}/logo.png"
