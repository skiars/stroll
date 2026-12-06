#!/usr/bin/env bash
# Launch a disposable workspace for trying the Messages panel and real app notifications.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
keep=false
prepare_only=false
for argument in "$@"; do
  case "$argument" in
    --keep) keep=true ;;
    --prepare-only) prepare_only=true; keep=true ;;
    --check-exit)
      cd "$root"
      exec env -u DISPLAY -u WAYLAND_DISPLAY cargo test --release --locked \
        --lib stack_exit_translates_together_and_recovers_from_its_current_opacity
      ;;
    -h | --help)
      cat <<'HELP'
Usage: scripts/messages-demo.sh [--keep] [--prepare-only] [--check-exit]

Build and launch Stroll with an isolated Git repository, config, and app state.
--keep          Keep the workspace and its state after Stroll closes.
--prepare-only  Create and keep the fixture without building or opening a window.
--check-exit    Check exit and interruption with a simulated clock on Linux or macOS.
HELP
      exit 0
      ;;
    *) printf 'Unknown argument: %s\n' "$argument" >&2; exit 2 ;;
  esac
done

work="$(mktemp -d "${TMPDIR:-/tmp}/stroll-messages-demo.XXXXXX")"
repo="$work/repo"
state="$work/state"
config="$work/config.toml"

cleanup() {
  if $keep; then
    printf '\nDemo files kept at %s\n' "$work"
  else
    if [[ -d "$repo/locked" ]]; then
      chmod u+w "$repo/locked"
    fi
    rm -rf -- "$work"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$repo/locked" "$state"

cat >"$repo/README.md" <<'MARKDOWN'
# Try Messages in Stroll

Use the bell in the upper-right corner to open Messages.

## Toast stack exit

- Click two or three different missing links below and keep the pointer over
  the document. Watch the right corner five seconds after the last click.
  The cards should keep their spacing, fade together in 180 ms, and move
  down just 6 px.
- Try another missing link just as the stack starts fading. The stack should
  brighten from its current opacity. This window is short. For a repeatable
  check at the midpoint of the fade, run this script with `--check-exit`.

## Toast stack timing

1. Click the missing Markdown link below, then click the missing text link
   about three seconds later. Keep the pointer away from the toast stack.
   The whole stack should fade about five seconds after the second message.
2. While the stack is visible, hover over it to expand it. Wait longer than
   five seconds, then move away. The countdown should resume when you leave.
3. After the stack fades, click a different missing link within one minute.
   Hover over the new toast to see the recent warnings again. Repeat after
   a minute to see the older warnings drop out. They are still in Messages.
4. Close a toast with ×, then click a different missing link. The closed
   toast stays out of the stack, and its details are still in Messages.
5. Generate an Info message below. After 10–15 seconds, trigger another
   missing link. The Info message should only be in Messages at that point.
   Repeat with the setup offer to see an actionable Info retained for one minute.

## Open failures and warnings

Try these links in Docs. Click the same missing file several times quickly,
then open Messages to see the combined count. Try the different links in
succession to check how many popups appear and what the panel retains.

- [Missing Markdown file](missing-notes.md)
- [Missing text file](missing-source.txt)
- [Another missing text file](missing-appendix.txt)
- [Missing heading in this document](#unavailable-section)

## Save failures

In Workspace, open `locked/notes.txt`, type something, and press Ctrl+S or
Command+S two or three times. Pause briefly between presses to let the app
finish each attempt. The parent folder is read-only. The tab should still
show an unsaved edit and the panel should retain the failure and its detail.

## Other message types

- **Info:** Open `scratch.txt` in Workspace. Use Edit → Format Document
  (Alt+Shift+F) with the editor focused to see the unavailable formatter message.
- **Success:** In Git, use the branch controls to create a branch or switch
  to the existing `demo/other` branch.
- **Action:** Open `tools-demo.ts` in Workspace to get the TypeScript setup offer.
  Open Messages and try its Dismiss action there. Install downloads the tools
  into this demo's state if you choose it.

## Try the controls

- Close a single popup with its visible ×. Then use the bell to hide all
  current popups in one click and inspect the retained messages.
- Enable Do Not Disturb, close Messages with Esc, and try the missing links
  again. Reopen Messages to check that they were recorded.
- Remove one message, then use Clear all messages to empty the list.
MARKDOWN

printf 'Edit this file and try to save it.\n' >"$repo/locked/notes.txt"
printf 'A plain text file with no formatter.\n' >"$repo/scratch.txt"
printf 'export const message = "Open Messages to revisit the setup offer";\n' >"$repo/tools-demo.ts"
printf '{"include":["tools-demo.ts"]}\n' >"$repo/tsconfig.json"

git -C "$repo" init -q
git -C "$repo" add -A
git -C "$repo" -c user.name=Demo -c user.email=demo@example.invalid \
  -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -qm "Set up the Messages demo"
git -C "$repo" branch demo/other
chmod a-w "$repo/locked"

cat >"$config" <<'TOML'
version = 1

[notifications]
do_not_disturb = false
TOML

printf 'Messages demo: %s\nOpen README.md in Docs for the interactive checklist.\n' "$repo"
if [[ "$(id -u)" == 0 ]]; then
  printf 'Run as a regular user to reproduce the read-only directory save failure.\n' >&2
fi
if $prepare_only; then
  exit 0
fi

printf '\nBuilding Stroll in release mode…\n'
(cd "$root" && cargo build --release --locked --bin stroll)

target="${CARGO_TARGET_DIR:-target}"
if [[ "$target" != /* ]]; then
  target="$root/$target"
fi
printf 'Launching Stroll with temporary app state…\n'
STROLL_GPUI_DATA="$state" STROLL_CONFIG="$config" STROLL_HOME="$work/tools" \
  "$target/release/stroll" --docs "$repo" README.md
