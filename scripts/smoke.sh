#!/usr/bin/env bash
# Manual end-to-end check of dirust M1 in a throwaway sandbox.
# Never touches your real files or your real journal.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -q
BIN="$PWD/target/release/dirust"

SANDBOX=$(mktemp -d)
export DIRUST_DATA_DIR="$SANDBOX/data" DIRUST_CONFIG_DIR="$SANDBOX/cfg"
ROOT="$SANDBOX/Downloads"
mkdir -p "$ROOT"
echo "una foto" > "$ROOT/foto.jpg"
echo "un pdf" > "$ROOT/factura.pdf"
echo "nombre raro" > "$ROOT/-rf [x] ñ.txt"
echo "== sandbox: $SANDBOX"

# M1 has no planner yet (that's M2): write the plan by hand, with real stamps.
python3 - "$ROOT" > "$SANDBOX/plan.json" <<'PY'
import json, os, sys
root = sys.argv[1]
def mv(name, sub):
    st = os.stat(f"{root}/{name}")
    return {"op": "move", "from": f"{root}/{name}", "to": f"{root}/{sub}/{name}",
            "stamp": {"size": st.st_size, "mtime_ns": st.st_mtime_ns}}
print(json.dumps({"format_version": 1, "kind": "organize", "roots": [root],
    "dest": root, "undo_of": None, "actions": [
        {"op": "create_dir", "path": f"{root}/Imagenes"},
        {"op": "create_dir", "path": f"{root}/Documentos"},
        mv("foto.jpg", "Imagenes"), mv("factura.pdf", "Documentos"),
        mv("-rf [x] ñ.txt", "Documentos")]}))
PY

step() { echo; echo "== $*"; }
step "1. apply sin --yes y sin terminal -> exit 3, no toca nada"
"$BIN" --json --no-input apply "$SANDBOX/plan.json" </dev/null && exit 1 || echo "exit $?"
step "2. apply --yes"
"$BIN" apply "$SANDBOX/plan.json" --yes
find "$ROOT" | sort
step "3. aplicar el mismo plan otra vez -> stale_plan, exit 1"
"$BIN" --json apply "$SANDBOX/plan.json" --yes && exit 1 || echo "exit $?"
step "4. history"
"$BIN" history
step "5. undo --dry-run (no cambia nada)"
"$BIN" undo --dry-run
step "6. undo --yes"
"$BIN" undo --yes
find "$ROOT" | sort
step "7. undo otra vez -> nothing_to_undo, exit 1"
"$BIN" --json undo --yes && exit 1 || echo "exit $?"
step "8. plan protegido (/etc) -> plan_rejected"
sed "s#$ROOT/foto.jpg\"#/etc/hostname\"#" "$SANDBOX/plan.json" > "$SANDBOX/evil.json"
"$BIN" --json apply "$SANDBOX/evil.json" --yes && exit 1 || echo "exit $?"
echo; echo "== OK. Borra el sandbox con: rm -rf $SANDBOX"
