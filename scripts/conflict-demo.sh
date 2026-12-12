#!/usr/bin/env bash
# Generate a disposable Git conflict test repository and launch Stroll to experience
# the inline conflict editor, Magic Wand rules, status bar popover, and Git panel flows.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
scenario="merge"
custom_dir=""
keep=false
prepare_only=false

usage() {
  cat <<'HELP'
Usage: scripts/conflict-demo.sh [--scenario merge|rebase|cherry-pick|revert|stash] [--dir <path>] [--keep] [--prepare-only]

Generate an isolated Git repository with realistic conflicts and launch Stroll.

Options:
  --scenario <name>  Conflict scenario to generate (default: merge):
                       merge        Full showcase (Magic Wand rules, tall sticky block, AA/UD/DU,
                                    image, binary, submodule, plus a clean modified file)
                       rebase       Multi-step 3-commit rebase paused at Step 1/3 (Step 2/3 also conflicts)
                       cherry-pick  2-commit cherry-pick sequence paused at Step 1/2
                       revert       Git revert conflict paused in progress
                       stash        Git stash pop unmerged conflict (no continue/abort op)
  --dir <path>       Create the workspace inside <path> instead of a temp dir (implies --keep)
  --keep             Keep the generated repo, config, and app state after Stroll exits
  --prepare-only     Prepare and keep the fixture without building or launching Stroll
  -h, --help         Show this help message
HELP
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --scenario)
      if [[ $# -lt 2 ]]; then
        printf 'Missing value for --scenario\n' >&2
        exit 2
      fi
      scenario="$2"
      shift 2
      ;;
    --scenario=*)
      scenario="${1#*=}"
      shift
      ;;
    --dir)
      if [[ $# -lt 2 ]]; then
        printf 'Missing value for --dir\n' >&2
        exit 2
      fi
      custom_dir="$2"
      keep=true
      shift 2
      ;;
    --dir=*)
      custom_dir="${1#*=}"
      keep=true
      shift
      ;;
    --keep)
      keep=true
      shift
      ;;
    --prepare-only)
      prepare_only=true
      keep=true
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      printf 'Unknown argument: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$scenario" in
  merge | rebase | cherry-pick | revert | stash) ;;
  *)
    printf 'Unsupported scenario: %s (expected: merge, rebase, cherry-pick, revert, stash)\n' "$scenario" >&2
    exit 2
    ;;
esac

if [[ -n "$custom_dir" ]]; then
  if [[ -e "$custom_dir" ]] && [[ -n "$(ls -A "$custom_dir" 2>/dev/null || true)" ]]; then
    printf 'Target directory is not empty: %s\n' "$custom_dir" >&2
    exit 1
  fi
  mkdir -p "$custom_dir"
  work="$(cd "$custom_dir" && pwd)"
else
  work="$(mktemp -d "${TMPDIR:-/tmp}/stroll-conflict-demo.XXXXXX")"
fi

repo="$work/repo"
state="$work/state"
config="$work/config.toml"

cleanup() {
  if $keep; then
    printf '\nConflict demo files kept at: %s\n' "$work"
  else
    rm -rf -- "$work"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$repo" "$state"

git_cmd() {
  git -C "$repo" \
    -c user.name="Demo User" \
    -c user.email="demo@example.invalid" \
    -c commit.gpgsign=false \
    -c core.autocrlf=false \
    -c core.hooksPath=/dev/null \
    "$@"
}

git_submod() {
  local dir="$1"
  shift
  git -C "$dir" \
    -c user.name="Demo User" \
    -c user.email="demo@example.invalid" \
    -c commit.gpgsign=false \
    -c core.autocrlf=false \
    -c core.hooksPath=/dev/null \
    "$@"
}

decode_base64() {
  if base64 --help 2>&1 | grep -q -- '--decode'; then
    base64 --decode
  else
    base64 -d
  fi
}

write_png_base() {
  decode_base64 <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAcklEQVR42u3bIQEAIBRDwZ8EgSQcmgyUBk0FduKZyfOr1sdJrgAAAPAMc+2vAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAJIAPEcBAIjqAq2LG46IdewpAAAAAElFTkSuQmCC
B64
}

write_png_ours() {
  decode_base64 <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAcklEQVR42u3boREAIBADwa+EYZDUSSn0CZoWyIozketTbcyTXAEAAOAZ+l5fBwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACQBeI4CABDVBWvAMXBWOQmMAAAAAElFTkSuQmCC
B64
}

write_png_theirs() {
  decode_base64 <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAcklEQVR42u3bIQEAIBRDwZ8EgSQOIchNE9BUYCeemTy/an2c5AoAAADPsNf8OgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAJwHMUAICoLqAhBazSueKYAAAAAElFTkSuQmCC
B64
}

init_base_repo() {
  git_cmd init -q -b main
}

build_merge_scenario() {
  init_base_repo
  mkdir -p "$repo/src" "$repo/docs" "$repo/notes" "$repo/assets" "$repo/data" "$repo/vendor"

  # Set up a local bare-free submodule origin so `vendor/submod` gets a real 160000 conflict.
  local submod_origin="$work/submod-origin"
  mkdir -p "$submod_origin"
  git_submod "$submod_origin" init -q -b main
  printf 'pub const SUBMOD_VERSION: u32 = 1;\n' >"$submod_origin/lib.rs"
  git_submod "$submod_origin" add -A
  git_submod "$submod_origin" commit -qm "submod: initial v1"

  cat >"$repo/README.md" <<'MARKDOWN'
# Stroll Conflict Editor Demo — Merge Scenario

This repository is paused in a `git merge feat/conflict-showcase` state covering every conflict type:

## What to try

1. **Status Bar Icon & Popover**
   - Look at the bottom-right status bar for the conflict icon (icon-only).
   - Click it to inspect unresolved/resolved files, jump directly to a file in the Workspace Editor, or edit the merge commit message.

2. **Git Page In-Place Conflict Resolution**
   - Open the Git panel: unresolved conflicts are grouped at the top with 2-letter badges (`UU`, `AA`, `UD`, `DU`, `DD`).
   - Click `src/magic_wand.rs` to open the single-column conflict editor right inside the Git page.
   - Click `src/clean_change.rs` at any time to verify switching smoothly back to the regular Diff viewer, then click a conflict file again.

3. **IDEA-Style Magic Wand (`src/magic_wand.rs`)**
   - Opening the file makes **zero automatic edits**.
   - Click the top **Magic Wand** button (or individual block wands) to watch 5 deterministic rules run in one atomic Undo step:
     1. Import block set merge (`use std::...`)
     2. Whitespace-only conflict
     3. Same-line disjoint word/token merge (`connect(...)`)
     4. Coarse conflict narrowing (`NonConflictingSubHunks`)
     5. Tree-sitter AST-safe independent additions (`helper_alpha` + `helper_beta`)
   - Notice the final ambiguous block (`mode()`) is conservatively left unresolved for your decision.
   - Press `Ctrl+Z` / `Cmd+Z` to test instant single-step Undo across the whole Magic Wand pass.

4. **Sticky Header, Base Preview, Navigation (`src/tall_sticky.rs`)**
   - Scroll halfway down the 60-line conflict block to see the `<<<<<<<` action bar stay pinned cleanly at the top.
   - Click **Base** to expand the Stage 1 ancestor inline without altering file text.
   - Use `Alt+F7` / `Alt+Shift+F7` (or `↑` / `↓` in the toolbar) to jump between conflicts.

5. **Special Conflicts**
   - `docs/both_added.md` (`AA`): both-added Markdown file with an ordinary `=======` heading outside the conflict.
   - `notes/deleted_by_them.txt` (`UD`) and `notes/deleted_by_us.txt` (`DU`).
   - `assets/logo.png`: side-by-side image conflict thumbnails (teal vs coral).
   - `data/payload.bin`: binary conflict card.
   - `vendor/submod`: submodule (`160000`) commit comparison card.
MARKDOWN

  cat >"$repo/src/magic_wand.rs" <<'RUST'
use std::collections::HashMap;
use std::fmt;

// Spacer 1: keeps each Magic Wand rule in its own conflict block.
pub fn spacer_one() -> u32 {
    let a = 1;
    let b = 2;
    a + b
}

pub fn timeout_seconds() -> u64 {
    let timeout = 30;
    timeout
}

// Spacer 2: keeps whitespace and token-merge demos separate.
pub fn spacer_two() -> u32 {
    let a = 3;
    let b = 4;
    a + b
}

pub fn open_connection(host: &str) -> String {
    format!("connect({host}, 8080, false)")
}

// Spacer 3: keeps token-merge and coarse narrowing separate.
pub fn spacer_three() -> u32 {
    let a = 5;
    let b = 6;
    a + b
}

pub fn process_pipeline(step: u32) -> u32 {
    let base_val = step + 1;
    let factor = 2;
    base_val * factor
}

// Spacer 4: keeps coarse narrowing and AST additions separate.
pub fn spacer_four() -> u32 {
    let a = 7;
    let b = 8;
    a + b
}

// --- extensions ---
// --- end ---

// Spacer 5: keeps AST additions and the ambiguous block separate.
pub fn spacer_five() -> u32 {
    let a = 9;
    let b = 10;
    a + b
}

pub fn mode() -> &'static str {
    "default"
}
RUST

  {
    printf 'pub fn tall_metrics(items: &[usize]) -> usize {\n'
    printf '    let mut total = 0;\n'
    for i in $(seq 1 56); do
      printf '    total += items.len() + %d;\n' "$i"
    done
    printf '    total\n}\n'
  } >"$repo/src/tall_sticky.rs"

  printf 'Shared base note for deleted-by-them.\n' >"$repo/notes/deleted_by_them.txt"
  printf 'Shared base note for deleted-by-us.\n' >"$repo/notes/deleted_by_us.txt"
  printf 'Shared base note for both-deleted.\n' >"$repo/notes/both_deleted.txt"
  write_png_base >"$repo/assets/logo.png"
  printf 'BASE\x00\x01\x02\x03BIN' >"$repo/data/payload.bin"
  printf 'pub fn clean_status() -> bool {\n    true\n}\n' >"$repo/src/clean_change.rs"

  git_cmd -c protocol.file.allow=always submodule add -q "$submod_origin" vendor/submod
  git_cmd add -A
  git_cmd commit -qm "base: initial project setup"

  # Feature branch (Theirs)
  git_cmd checkout -qb feat/conflict-showcase

  cat >"$repo/src/magic_wand.rs" <<'RUST'
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

// Spacer 1: keeps each Magic Wand rule in its own conflict block.
pub fn spacer_one() -> u32 {
    let a = 1;
    let b = 2;
    a + b
}

pub fn timeout_seconds() -> u64 {
    let  timeout = 30;   
    timeout
}

// Spacer 2: keeps whitespace and token-merge demos separate.
pub fn spacer_two() -> u32 {
    let a = 3;
    let b = 4;
    a + b
}

pub fn open_connection(host: &str) -> String {
    format!("connect({host}, 9090, true)")
}

// Spacer 3: keeps token-merge and coarse narrowing separate.
pub fn spacer_three() -> u32 {
    let a = 5;
    let b = 6;
    a + b
}

pub fn process_pipeline(step: u32) -> u32 {
    let base_val = step + 1;
    let factor = 4;
    base_val * factor
}

// Spacer 4: keeps coarse narrowing and AST additions separate.
pub fn spacer_four() -> u32 {
    let a = 7;
    let b = 8;
    a + b
}

// --- extensions ---
pub fn helper_beta() -> usize {
    2
}
// --- end ---

// Spacer 5: keeps AST additions and the ambiguous block separate.
pub fn spacer_five() -> u32 {
    let a = 9;
    let b = 10;
    a + b
}

pub fn mode() -> &'static str {
    "safe"
}
RUST

  {
    printf 'pub fn tall_metrics(items: &[usize]) -> usize {\n'
    printf '    let mut total = 0;\n'
    for i in $(seq 1 56); do
      printf '    total += items.len() * 2 + %d; // incoming\n' "$i"
    done
    printf '    total\n}\n'
  } >"$repo/src/tall_sticky.rs"

  mkdir -p "$repo/docs"
  cat >"$repo/docs/both_added.md" <<'MARKDOWN'
Setext Title
=======

Normal prose outside any conflict.

## Feature Notes
- Added by incoming branch `feat/conflict-showcase`.
MARKDOWN

  git_cmd rm -q notes/deleted_by_them.txt
  printf 'Incoming branch kept and updated this note.\n' >"$repo/notes/deleted_by_us.txt"
  git_cmd rm -q notes/both_deleted.txt
  write_png_theirs >"$repo/assets/logo.png"
  printf 'THEIRS\x00\xff\xfe\xfdBIN' >"$repo/data/payload.bin"

  printf 'pub const SUBMOD_VERSION: u32 = 2;\n// incoming endpoint\n' >"$submod_origin/lib.rs"
  git_submod "$submod_origin" add -A
  git_submod "$submod_origin" commit -qm "feat: update submodule endpoint"
  git_submod "$repo/vendor/submod" -c protocol.file.allow=always fetch -q
  git_submod "$repo/vendor/submod" checkout -q origin/main

  git_cmd add -A
  git_cmd commit -qm "feat: showcase incoming changes"

  # Main branch (Ours)
  git_cmd checkout -q main

  cat >"$repo/src/magic_wand.rs" <<'RUST'
use std::collections::HashMap;
use std::fmt;
use std::io;

// Spacer 1: keeps each Magic Wand rule in its own conflict block.
pub fn spacer_one() -> u32 {
    let a = 1;
    let b = 2;
    a + b
}

pub fn timeout_seconds() -> u64 {
    let timeout = 45;
    timeout
}

// Spacer 2: keeps whitespace and token-merge demos separate.
pub fn spacer_two() -> u32 {
    let a = 3;
    let b = 4;
    a + b
}

pub fn open_connection(addr: &str) -> String {
    format!("connect({addr}, 8080, false)")
}

// Spacer 3: keeps token-merge and coarse narrowing separate.
pub fn spacer_three() -> u32 {
    let a = 5;
    let b = 6;
    a + b
}

pub fn process_pipeline(step: u32) -> u32 {
    let base_val = step + 10;
    let factor = 8;
    base_val * factor
}

// Spacer 4: keeps coarse narrowing and AST additions separate.
pub fn spacer_four() -> u32 {
    let a = 7;
    let b = 8;
    a + b
}

// --- extensions ---
pub fn helper_alpha() -> usize {
    1
}
// --- end ---

// Spacer 5: keeps AST additions and the ambiguous block separate.
pub fn spacer_five() -> u32 {
    let a = 9;
    let b = 10;
    a + b
}

pub fn mode() -> &'static str {
    "fast"
}
RUST

  {
    printf 'pub fn tall_metrics(items: &[usize]) -> usize {\n'
    printf '    let mut total = 0;\n'
    for i in $(seq 1 56); do
      printf '    total += items.len() * 3 + %d; // current\n' "$i"
    done
    printf '    total\n}\n'
  } >"$repo/src/tall_sticky.rs"

  mkdir -p "$repo/docs"
  cat >"$repo/docs/both_added.md" <<'MARKDOWN'
Setext Title
=======

Normal prose outside any conflict.

## Main Notes
- Added by local branch `main`.
MARKDOWN

  printf 'Local main branch updated this note.\n' >"$repo/notes/deleted_by_them.txt"
  git_cmd rm -q notes/deleted_by_us.txt
  git_cmd rm -q notes/both_deleted.txt
  write_png_ours >"$repo/assets/logo.png"
  printf 'OURS\x00\x10\x20\x30BIN' >"$repo/data/payload.bin"

  git_submod "$submod_origin" checkout -q HEAD~1
  printf 'pub const SUBMOD_VERSION: u32 = 3;\n// main security fix\n' >"$submod_origin/lib.rs"
  git_submod "$submod_origin" add -A
  local submod_main_oid
  git_submod "$submod_origin" commit -qm "fix: harden submodule timeout"
  submod_main_oid="$(git_submod "$submod_origin" rev-parse HEAD)"
  git_submod "$repo/vendor/submod" -c protocol.file.allow=always fetch -q "$submod_origin" "$submod_main_oid"
  git_submod "$repo/vendor/submod" checkout -q "$submod_main_oid"

  git_cmd add -A
  git_cmd commit -qm "main: diverge before merge"

  # Trigger the merge conflict (expected non-zero exit code 1)
  git_cmd -c protocol.file.allow=always merge feat/conflict-showcase >/dev/null 2>&1 || true

  # Add a clean unstaged modification so user can test switching between conflicts and regular diffs.
  cat >"$repo/src/clean_change.rs" <<'RUST'
pub fn clean_status() -> bool {
    // Normal unstaged change outside the merge conflicts
    true
}
RUST
}

build_rebase_scenario() {
  init_base_repo
  mkdir -p "$repo/src"

  cat >"$repo/README.md" <<'MARKDOWN'
# Stroll Conflict Editor Demo — Multi-Step Rebase Scenario

This repository is paused at **Step 1/3** of `git rebase main` on `feat/retry-policy`.

## What to try

1. **Clear Rebase Side Labels**
   - Stage 2 (top pill / left semantics) is labeled as **Target** (`main`).
   - Stage 3 (separator pill / right semantics) is labeled as **Replaying** (current commit hash & subject).
   - Notice `=======` displays **Replaying** rather than `Incoming`.

2. **Multi-Step Auto-Advance**
   - Resolve `src/config.rs` and `src/retry.rs`, clicking **Mark Resolved & Next** (`Cmd/Ctrl+Enter`).
   - Click **Continue** in the Git page banner (or status bar popover): Step 2/3 (`feat: add jitter flag`) will also conflict in `src/retry.rs`, and the Git page will automatically open Step 2/3's conflict!
   - Test **Skip** (with confirmation dialog) or resolve Step 2/3 and **Continue** to finish Step 3/3 cleanly.
   - Or click **Abort** at any time to restore `feat/retry-policy` back to its pre-rebase state.
MARKDOWN

  cat >"$repo/src/config.rs" <<'RUST'
pub const MAX_RETRIES: u32 = 3;
pub const BASE_DELAY_MS: u64 = 100;
RUST

  cat >"$repo/src/retry.rs" <<'RUST'
pub fn backoff_ms(attempt: u32) -> u64 {
    attempt as u64 * 100
}

pub fn jitter_enabled() -> bool {
    false
}
RUST

  git_cmd add -A
  git_cmd commit -qm "base: initial retry module"

  # Feature branch with 3 commits to rebase
  git_cmd checkout -qb feat/retry-policy

  cat >"$repo/src/config.rs" <<'RUST'
pub const MAX_RETRIES: u32 = 5;
pub const BASE_DELAY_MS: u64 = 250;
RUST
  cat >"$repo/src/retry.rs" <<'RUST'
pub fn backoff_ms(attempt: u32) -> u64 {
    attempt as u64 * 250
}

pub fn jitter_enabled() -> bool {
    false
}
RUST
  git_cmd add -A
  git_cmd commit -qm "feat: tune retry backoff"

  cat >"$repo/src/retry.rs" <<'RUST'
pub fn backoff_ms(attempt: u32) -> u64 {
    attempt as u64 * 250
}

pub fn jitter_enabled() -> bool {
    true
}
RUST
  git_cmd add -A
  git_cmd commit -qm "feat: add jitter flag"

  printf 'Retry policy notes.\n' >"$repo/RETRY_NOTES.md"
  git_cmd add -A
  git_cmd commit -qm "docs: document retry defaults"

  # Advance main so both commit 1 and commit 2 conflict during rebase
  git_cmd checkout -q main
  cat >"$repo/src/config.rs" <<'RUST'
pub const MAX_RETRIES: u32 = 4;
pub const BASE_DELAY_MS: u64 = 150;
RUST
  cat >"$repo/src/retry.rs" <<'RUST'
pub fn backoff_ms(attempt: u32) -> u64 {
    (1u64 << attempt.min(6)) * 150
}

pub fn jitter_enabled() -> bool {
    option_env!("ENABLE_JITTER").is_some()
}
RUST
  git_cmd add -A
  git_cmd commit -qm "main: exponential backoff and env jitter"

  git_cmd checkout -q feat/retry-policy
  git_cmd rebase main >/dev/null 2>&1 || true
}

build_cherry_pick_scenario() {
  init_base_repo
  mkdir -p "$repo/src"

  cat >"$repo/README.md" <<'MARKDOWN'
# Stroll Conflict Editor Demo — Cherry-Pick Sequence Scenario

This repository is paused at **Step 1/2** of a multi-commit `git cherry-pick` sequence.

## What to try
- Inspect the `Cherry-pick` status bar popover and Git page banner (with `Continue`, `Skip`, `Abort`).
- Resolve `src/picker.rs`, click **Mark Resolved**, then click **Continue** to advance to Step 2/2.
MARKDOWN

  cat >"$repo/src/picker.rs" <<'RUST'
pub fn first_setting() -> &'static str {
    "base-one"
}

pub fn second_setting() -> &'static str {
    "base-two"
}
RUST
  git_cmd add -A
  git_cmd commit -qm "base: initial picker"

  git_cmd checkout -qb source-branch
  cat >"$repo/src/picker.rs" <<'RUST'
pub fn first_setting() -> &'static str {
    "picked-one"
}

pub fn second_setting() -> &'static str {
    "base-two"
}
RUST
  git_cmd add -A
  git_cmd commit -qm "feat: pick part one"
  local c1
  c1="$(git_cmd rev-parse HEAD)"

  cat >"$repo/src/picker.rs" <<'RUST'
pub fn first_setting() -> &'static str {
    "picked-one"
}

pub fn second_setting() -> &'static str {
    "picked-two"
}
RUST
  git_cmd add -A
  git_cmd commit -qm "feat: pick part two"
  local c2
  c2="$(git_cmd rev-parse HEAD)"

  git_cmd checkout -q main
  cat >"$repo/src/picker.rs" <<'RUST'
pub fn first_setting() -> &'static str {
    "main-one"
}

pub fn second_setting() -> &'static str {
    "main-two"
}
RUST
  git_cmd add -A
  git_cmd commit -qm "main: diverge both settings"

  git_cmd cherry-pick "$c1" "$c2" >/dev/null 2>&1 || true
}

build_revert_scenario() {
  init_base_repo
  mkdir -p "$repo/src"

  cat >"$repo/README.md" <<'MARKDOWN'
# Stroll Conflict Editor Demo — Revert Scenario

This repository is paused during a `git revert` with a conflict in `src/feature.rs`.

## What to try
- Resolve `src/feature.rs` using the inline conflict editor, click **Mark Resolved**, and click **Continue** (or **Skip** / **Abort**).
MARKDOWN

  printf 'pub fn value() -> i32 { 1 }\n' >"$repo/src/feature.rs"
  git_cmd add -A
  git_cmd commit -qm "base: value 1"

  printf 'pub fn value() -> i32 { 2 }\n' >"$repo/src/feature.rs"
  git_cmd add -A
  git_cmd commit -qm "feat: set value to 2"
  local target
  target="$(git_cmd rev-parse HEAD)"

  printf 'pub fn value() -> i32 { 3 }\n' >"$repo/src/feature.rs"
  git_cmd add -A
  git_cmd commit -qm "feat: update value to 3"

  git_cmd revert "$target" >/dev/null 2>&1 || true
}

build_stash_scenario() {
  init_base_repo
  mkdir -p "$repo/src"

  cat >"$repo/README.md" <<'MARKDOWN'
# Stroll Conflict Editor Demo — Stash Pop Scenario

This repository has an unmerged conflict in `src/work.rs` from `git stash pop` (no `MERGE_HEAD` / `REBASE_HEAD`).

## What to try
- Notice that the status bar popover and Git page banner cleanly show **Unmerged Changes** with **no bogus Continue/Skip/Abort buttons**.
- Resolve `src/work.rs` and click **Mark Resolved** — once staged, the status bar conflict icon disappears automatically.
MARKDOWN

  printf 'pub fn work() -> &'\''static str {\n    "base"\n}\n' >"$repo/src/work.rs"
  git_cmd add -A
  git_cmd commit -qm "base: initial work"

  printf 'pub fn work() -> &'\''static str {\n    "stashed-wip"\n}\n' >"$repo/src/work.rs"
  git_cmd stash push -qm "wip: local experiment"

  printf 'pub fn work() -> &'\''static str {\n    "committed-main"\n}\n' >"$repo/src/work.rs"
  git_cmd add -A
  git_cmd commit -qm "main: update work"

  git_cmd stash pop -q >/dev/null 2>&1 || true
}

case "$scenario" in
  merge) build_merge_scenario ;;
  rebase) build_rebase_scenario ;;
  cherry-pick) build_cherry_pick_scenario ;;
  revert) build_revert_scenario ;;
  stash) build_stash_scenario ;;
esac

cat >"$config" <<'TOML'
version = 1
TOML

printf 'Conflict demo (%s) ready at: %s\n' "$scenario" "$repo"
printf 'Open README.md inside the repo for the interactive checklist.\n'
if $prepare_only; then
  printf '\nLaunch Stroll against this fixture with:\n'
  printf '  STROLL_GPUI_DATA=%q STROLL_CONFIG=%q STROLL_HOME=%q %q %q\n' \
    "$state" "$config" "$work/tools" "$root/target/release/stroll" "$repo"
  exit 0
fi

printf '\nBuilding Stroll in release mode…\n'
(cd "$root" && cargo build --release --locked --bin stroll)

target="${CARGO_TARGET_DIR:-target}"
if [[ "$target" != /* ]]; then
  target="$root/$target"
fi

printf 'Launching Stroll with isolated app state…\n'
STROLL_GPUI_DATA="$state" STROLL_CONFIG="$config" STROLL_HOME="$work/tools" \
  "$target/release/stroll" "$repo"
