#!/usr/bin/env bash
# Manual end-to-end check of dirust (M1 safety core, M2 organize, M2b AI templates, M3 usage) in a throwaway sandbox.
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

# M2: organize. Files must be older than min_age (60 s) or they are in_use.
ORG="$SANDBOX/Descargas"
mkdir -p "$ORG"
echo "foto" > "$ORG/vacaciones.jpg"; echo "pdf" > "$ORG/recibo.pdf"
echo "zip" > "$ORG/backup.zip"; echo "raro" > "$ORG/-rf [x] ñ.txt"
touch -d '2 hours ago' "$ORG"/*
step "9. organize --dry-run (no cambia nada)"
"$BIN" organize "$ORG" --dry-run
step "10. organize sin --yes y sin terminal -> exit 3 con plan_file"
OUT=$("$BIN" --json organize "$ORG" </dev/null) && exit 1 || echo "exit $?"
PLAN=$(printf '%s' "$OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["error"]["details"]["plan_file"])')
echo "plan guardado: $PLAN"
step "11. apply del plan revisado"
"$BIN" apply "$PLAN" --yes
find "$ORG" | sort
step "12. organize otra vez -> 0 acciones (idempotente)"
MOVES=$("$BIN" --json organize "$ORG" --dry-run | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["totals"]["moves"])')
[ "$MOVES" = 0 ] || { echo "esperaba 0 movimientos, hubo $MOVES"; exit 1; }
echo "0 movimientos"
step "13. undo --yes"
"$BIN" undo --yes
find "$ORG" | sort

# M2b: scan, leftovers, assignments, hand placements.
AI="$SANDBOX/Fotos"
mkdir -p "$AI"
for d in 12 13 14; do echo "boda $d" > "$AI/2023-05-$d Boda.jpg"; done
echo "playa" > "$AI/2023-06-01 Playa.jpg"; echo "nota" > "$AI/nota suelta.txt"
touch -d '2 hours ago' "$AI"/*
cat > "$SANDBOX/fotos.toml" <<'TOML'
name = "fotos"
[[rules]]
match = { name = "{year:d4}-{month:d2}-{day:d2} {event:a}" }
path = "{year}/{event}"
TOML
get() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
expect() { [ "$1" = "$2" ] || { echo "esperaba '$2', hubo '$1'"; exit 1; }; echo "ok: $1"; }
step "14. scan --json trae name_shapes con patron"
expect "$("$BIN" --json scan "$AI" | get 'd["data"]["name_shapes"][0]["pattern"]')" '{n0:d4}-{n1:d2}-{n2:d2} {w0:a}'
step "15. organize --leftovers: solo sobra la nota"
expect "$("$BIN" --json organize "$AI" -t "$SANDBOX/fotos.toml" --leftovers --dry-run \
    | get '[f["path"] for f in d["data"]["leftovers"]["files"]]')" "['nota suelta.txt']"
step "16. --assign por stdin -> plan revisado -> apply"
OUT=$(echo '{"version": 1, "assign": {"nota suelta.txt": "Recuerdos/Boda"}}' \
    | "$BIN" --json organize "$AI" -t "$SANDBOX/fotos.toml" --assign -) && exit 1 || echo "exit $?"
"$BIN" apply "$(printf '%s' "$OUT" | get 'd["error"]["details"]["plan_file"]')" --yes
[ -f "$AI/Recuerdos/Boda/nota suelta.txt" ] && [ -f "$AI/2023/Boda/2023-05-12 Boda.jpg" ]
find "$AI" | sort
step "17. organize -R -t by-type respeta lo colocado a mano"
expect "$("$BIN" --json organize "$AI" -t by-type -R --yes | get 'd["data"]["skipped"]["by_reason"]["hand_placed"]')" 1
[ -f "$AI/Recuerdos/Boda/nota suelta.txt" ]
# M3: usage.
USE="$SANDBOX/Uso"
mkdir -p "$USE/app/node_modules" "$USE/.cache"
head -c 300000 /dev/urandom > "$USE/app/node_modules/lib.js"
head -c 100000 /dev/urandom > "$USE/.cache/blob"
sync -f "$USE"
step "18. usage: arbol con barras, cuenta ocultos y node_modules"
"$BIN" usage "$USE"
step "19. usage --json"
expect "$("$BIN" --json usage "$USE" --top 1 | get 'd["data"]["totals"]["files"], d["data"]["largest_files"][0]["path"]')" "2 app/node_modules/lib.js"
echo; echo "== all steps passed"
echo "== OK. Borra el sandbox con: rm -rf $SANDBOX"
