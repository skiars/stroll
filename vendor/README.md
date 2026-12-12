# GPUI patches

- Linux clipboard sources advertise the MIME types of their images and send
  the original encoded bytes on Wayland and X11. Wayland offers retain the
  payload they advertised if a new item is copied before a receiver requests it.
  Verify code screenshots with an external clipboard reader in a desktop session.

- Source selection screenshots use the editor's syntax styles, tab stops, and
  measured wrap rows, including rows outside the viewport. GPUI rasterizes the
  shaped text independently of the window framebuffer at the current display
  and UI scale. Run the `code_screenshot` tests and the `editor_editing` and
  `ui_scale` integration tests.

- Metal renders in-window backdrop filters in scene draw order. AppKit uses
  the shared translucent material for popups, including terminal Find.
  On macOS, run `cargo test --release --locked --test popups` to check the
  filter material, rounded clipping, and foreground paint order offscreen.

- The shared Find panel has a compact, single-line presentation for the
  floating terminal search. It uses the shared query compiler for whole-word
  and regex matching and refreshes when terminal output changes. The floating
  panel uses the shared translucent popup material on platforms with backdrop
  blur. Run the `terminal_find` headless tests.

- The shared source and document Find panel accepts an application-provided
  history. Up and Down browse history when the query input has focus and
  restore the draft when returning to the newest position. Rendered document
  Find recalls entries compatible with its literal, single-line search. Run
  the `markdown_and_source_find_share_search_history` headless test to
  verify recall across both targets.

- After Stroll's shared notification timeout, the stack keeps its sampled card
  positions and fades while moving down 6 px over 180 ms. A new card reverses
  the fade from its current opacity. The
  `stack_exit_translates_together_and_recovers_from_its_current_opacity`
  headless test checks the rendered positions and opacity. A persistent card
  in the same stack stays opaque and stationary during the idle fade. The
  `persistent_toast_stays_visible_during_the_shared_idle_fade` test covers
  the mixed stack.

- Stroll's in-app message stack opts into a shared idle timeout and per-message
  recent lifetimes. The notification list revives recent cards after idle
  fade, pauses the stack on hover or focus, and forgets explicitly closed cards.
  Run the `workspace::toast::tests` headless tests for timing and dismissal.

- Existing text input clear buttons match the file tab close geometry with a
  20 px click target, a 14 px X icon, and a 6 px corner radius. A trailing clear
  button has equal top, bottom, and right insets. The
  `clearing_commit_search_restores_history_and_preserves_explicit_picks`
  headless test checks hover geometry, clicking outside the icon, and focus
  returning to the input.

- `Input` preserves explicit trailing padding (`padding.right`) supplied by the
  caller when rendering a suffix, and `Settings` aligns its sidebar search
  icon's horizontal inset with its vertical insets inside the input border.
  Run `cargo test --release --locked --lib workspace::locator::layout_tests` and
  `cargo test --release --locked --lib workspace::settings::tests` to check the
  search-input insets.

- Settings navigation uses the full sidebar width for its scrollbar overlay.
  Individual navigation rows retain their existing padding, placing the thin
  scrollbar in the right gutter. Settings pages can override their group
  padding and place a trailing action in the title row. The
  `shortcut_settings_records_validates_and_saves` headless test covers
  shortcut columns, keyboard capture, and the settings sidebar gutter.

- Editor hover Markdown accepts application rendering extensions. Stroll reuses
  its reading preview's math, Mermaid, alert, and task table extensions in the
  hover, including rich Markdown in paired translations. The copy button
  floats in the top-right corner with a transparent resting background and
  leaves the content width available to documentation and diagnostics. Its
  icon stays faint until the pointer approaches the control. Run
  `cargo test --release --locked --lib workspace_lsp_hover_renders` and the
  `popups` and `editor_popup_bounds` integration tests.
- Markdown source and the reading view share previews for local Markdown
  sections, numbered source excerpts, and images. Source excerpts use the
  configured code font and highlight the linked line with up to three preceding
  lines of context. Reading previews show the destination path as the first
  line of the scrollable content, with the card placed clear of the link row.
  Escape dismisses an interactive text
  tooltip even when another pane has keyboard focus. LSP documentation opens
  local link destinations on click across source formats. The copy control
  floats over the top-right corner of the scrollable content.
  Run `cargo test --release --locked --lib lsp_hover_links_navigate` and
  `cargo test --release --locked --lib workspace_markdown` for the link tests.
- macOS AppKit menus use the highest-precedence key binding that matches the
  menu context, consistent with in-app menus. This keeps the primary shortcut
  visible when a command has multiple alternatives. Run
  `cargo test --release --locked -p gpui-pre-macos --lib native_menu_uses_the_highest_priority_applicable_binding`
  on macOS.
- The Marksman installation toast opts into pointer passthrough for its
  background. Its buttons still handle their own clicks, so the notice can
  coexist with the controls in the Markdown source editor.
- Notification close buttons stay visible and reserve room beside the message.
  The `only_explicit_toast_closure_calls_user_dismiss` headless test clicks the
  close button without a preceding hover.

The patched crates are the crates.io releases selected in Cargo.lock.
The published licenses are included. The local manifests omit example and
benchmark targets. The application integration tests live in `tests/`.

- GPUI windows multiply display DPI by an independent UI scale, with native
  input and IME geometry converted at the platform boundary. Menus use the
  scaled viewport. Client window shadows, resize zones, and the space
  reserved for native title-bar buttons retain their native sizes. Run the
  `ui_scale` tests along with the popup and scrolling integration tests.
- Title-bar movement requires the left button to still be held when the
  pointer moves. The `topbar` integration test covers pointer reentry without
  a mouse-up after a compositor has taken over resizing.
- Popups with the default anchor align their left edge with the trigger and
  align their right edge with the trigger when the measured content exceeds
  the space to the right. The `popups` integration tests cover both alignments
  during resize and fixed anchors.

| Crate | Release | Local changes |
| --- | --- | --- |
| giallo | 0.6.0 | Stateful line tokenization with resumable grammar checkpoints and byte ranges. The crate retains its upstream EUPL-1.2 license. |
| gpui-pre | 0.3.12 | Backdrop draw ordering, cached scene replay, paint-only exit frames, smooth wheel scrolling, touchpad momentum estimated from input timestamps with per-frame scroll delta coalescing, device-pixel alignment for scrolled document content, paint boundaries for overlays and scroll regions, detection of solid vector paths reusable as document content moves, per-frame atlas and bounds lookup reuse for repeated glyphs, document thumbnail caching by draw size, per-image linear or nearest-neighbor sampling, skipped texture atlas allocation for images outside the clip region, element bounds in release tests with `test-support`, client decorations in test windows, Linux and Windows text rendering presets with cached fractional glyph positions, dashed and dotted text underlines with device-pixel clipping, and typed file clipboard helpers |
| gpui-pre-wgpu | 0.3.12 | Nearest-neighbor image sampling with exact atlas texel reads, region-limited two-pass blur, a copyable intermediate target, retained document content beneath overlays and GPU instances for stationary overlays, direct downsampling from document content with the first live-blur pass combined, blur texture reuse by sample tile, GPU timings for each blur stage, culling of outer-shadow geometry inside overlays, tile index buffer reuse, merging of adjacent repaint regions and skipping batches outside them, and Swash glyph rasterization with device-pixel offsets and configurable hinting |
| gpui-pre-windows | 0.3.12 | Nearest-neighbor image sampling with exact atlas texel reads, region-limited two-pass backdrop blur in the DirectX renderer, support for overlay paint boundaries, configurable DirectWrite grid fitting and fractional glyph positioning, and native file clipboard formats |
| gpui-pre-macos | 0.3.12 | Precise wheel classification using both native gesture and momentum phases, preserving AppKit gesture scrolling |
| gpui-pre-apple | 0.3.12 | Region-limited backdrop blur in the Metal renderer and nearest-neighbor image sampling, with shader bindings generated from the adjacent patched GPUI crate |
| gpui-pre-linux | 0.3.12 | Forwarding of Wayland touchpad gesture phases, scroll deltas, and `AxisStop` timestamps, with timing for submission return, frame callbacks, and compositor presentation feedback, Wayland file clipboard formats, non-reentrant `XDPEventSource` window callbacks, and read-only `active_window` borrow |
| gpui-base | 0.9.1 | A gutter strip flush with the editor's left edge, shared popup fade and popover and tooltip exit lifecycle, managed tooltip requests with optional positioning and paint-only presentation, shared tooltip origin motion for entrances and adjacent triggers, progressive editor soft wrapping, source-anchored inline labels with wrapping and hit testing, and a logical viewport observer, silent range updates, oriented multi-selection snapshots and restoration, and bounded peer scrolling for projected editors, smooth wheel scrolling for text inputs and scroll wrappers, fade-only scrollbar exits that hold their position, persistent code-editor and document scrollbars, Markdown image click handling, a shared data URL image decoder, Markdown extensions installed before the first parse, diagnostic underline precedence over semantic and link styles, shared hover state for overlapping diagnostics and asynchronous documentation, code action request lifecycles and line probes, and tagged editor undo transactions for multi-file edits and external Git changes, and text-only snapshots of completed undo and redo groups, workspace code fence aliases for hover providers, and an optional per-editor Enter edit using the shared editor history, completion provider input hooks, atomic candidate edits, Backspace/local menu filtering, inlay hint anchor remapping across same-line edits, IME language-feature pause with real InputEdit updates, diagnostic equality/subset/line-retention helpers, broken-parse semantic token preservation with confirmation re-fetch, and row-keyed code action lightbulb continuity |
| gpui-component | 0.9.1 | Shared popup material and seamless Popover arrows, managed tooltip triggers with immediate exit after hover handoff, accessible checkable callback menu items, split buttons with standard button heights and matching corner radii, in-window menu host, editor hover lifecycle, version-checked completion menu selection, selection preservation within an active placement session, a single hover surface for documentation and Web-style diagnostic rows, flat documentation code blocks in editor popovers, embedded code action previews and diagnostic shortcuts in the shared hover surface, inline code action indicators, re-exported editor inlay labels, background syntax highlighting with a 2 ms synchronous incremental parse fast path, code delimiter captures and Markdown injections in diff highlighting, shared Bash filename and shebang detection for editors and diffs, scoped syntax tokenizers and fence aliases shared by editor, diff, and Markdown rendering, and parser factories reused for editing syntax context, incremental diff loading and navigation, path-based file reconciliation, layer-aware source anchors, and pixel offsets for projected diff viewports, Markdown image click forwarding and data URL image decoder re-export, per-field reset buttons in settings, per-button tooltip placement and delay restart options, per-instance checkbox indicator colors including temporary input blocking, a notification icon that shares the first line's top edge, thin non-content scrollbars with an 800 ms idle hold and 300 ms exit, a scrollbar-motion accessor for custom-painted indicators, inset 22 px circular window-control highlights with full-size hit areas, glyphs aligned to the highlight across display scales, balanced coverage for the minimize stroke at 1×, distinct hover and pressed backgrounds in both themes, and a solid red close state, and extended code theme captures, text decoration, and code-surface colors |

- The source editor can suspend native text input and draw an opaque block
  caret with contrasting shaped glyphs. Empty cells use the font's space
  advance. Modal clicks use source glyph cells and place the caret over the
  last character at a nonempty row end, including around inlay hints and
  soft wraps. Modal selections keep an inclusive caret independently of edit
  ranges, including rectangular spans through tabs and short lines. Modal
  vertical navigation reaches the empty row after a final line break. It uses
  the shared scroll animation and honors reduced motion.
  Keyboard reveals resolve against the current viewport after wrapping. Scroll
  retargets preserve the active animation's speed as background wrap batches
  change the pixel offset of the same source rows. Run
  `cargo test --release --locked --lib vim_cold_end_jump_with_held_k`.
  Edit transactions group modal changes in the shared undo history. Draft
  snapshots can checkpoint committed edits inside an open atomic transaction
  while leaving live undo grouping intact. Marked IME text stays out of these
  snapshots. Run the `vim_` and `workspace::edit_history::tests` workspace tests
  and the `vim_caret` integration test.

- File editors can attach original bytes to individual UTF-8 replacement
  characters. Edits move surviving markers and line transfers carry their
  bytes. Undo restores removed markers in the same transaction as the text.
  History snapshots preserve those bytes
  and still read snapshots created before markers were added. Run
  `cargo test --release --locked --lib malformed_utf8`.

- Markdown image context-menu handlers receive both the image source and its
  enclosing link, including resolved reference links. The handler is opt-in
  and preserves primary image clicks. Run the `markdown_link_context_menu`
  workspace test and the `documents` integration tests.

- Markdown readers can center their virtualized rows within a full-width
  scroll viewport. Inline graphics, formulas, wide tables, and opted-in code
  blocks use horizontal gestures, Shift-wheel, and a draggable scrollbar.
  Vertical input over those blocks continues through to the document.
  Run the `docs::tests::markdown_` reader tests and the `documents` and
  `smooth_scroll` integration tests.

- The Markdown reader and editor preview lay out GFM tables using the
  virtual list's current item width. Column widths use cached shaped text
  measurements. Cells wrap and use tighter padding as the pane narrows. If
  the minimum readable column widths or fixed inline elements exceed the
  pane, the grid keeps a single header row and scrolls horizontally within
  its frame. Wrapped inline code counts its insets once per visual line.
  Body cells written as numbered or hyphen-prefixed items separated by
  `<br>` use a shared marker gutter. Continuations align with the item text
  using the normal cell line height, and plain/source copy preserves the
  original marks. Run the `markdown_roadmap_table`, `markdown_table_`,
  narrow-table, and wide-block tests with the document suite.

- Static HTML blocks can refine native layout with `align` and inline
  declarations for dimensions, margins, padding, borders, backgrounds,
  colors, common text properties, and opacity. The text stays in the
  document's native selection flow. Inline SVG blocks use the existing
  image pipeline and support vector shapes, text, and local SVG definitions.
  A `span` supports foreground color, solid backgrounds, underline, and
  line-through in Markdown prose and raw HTML. The renderer uses the native
  monospace box for `kbd` and shifts smaller text for `sup` and `sub`.
  HTML ordered lists accept a signed integer `start`. Wrapped center- and
  right-aligned text uses the painted row positions for selection and click
  targeting. Find can reveal text inside raw HTML blocks in Markdown and
  paints matches above inline backgrounds.
  See [the HTML rendering example](../examples/html-rendering.md) and run the
  `markdown_html_` reader tests.

- Markdown prose companions render below native paragraphs, headings, and
  table cells at their source offsets. The companion stays outside the
  source selection, search, and anchor model. Run the `document_translation`
  tests for bilingual layout and editor preview behavior.

- Markdown headings accept display prefixes at their source offsets. Wrapped
  heading text stays aligned beside the prefix, and the prefix stays outside
  the source selection, search, and anchor model. Run the
  `markdown_section_numbers` reader tests.

- The Markdown reader converts the source AST it already uses for document
  metadata into the native text tree on its background preparation task. The
  text view initializes from that tree and uses it as the baseline for subsequent
  appends. Run the `documents` integration tests and the Markdown preview and
  document reload tests.

- Parsed SVGs supply intrinsic image sizes during layout and rasterize on a
  background worker at the snapped device-pixel paint size. The shared cache
  coalesces identical jobs, retains the previous raster during continuous
  resizing, and removes evicted textures from the atlas. Markdown SVGs and
  generated graphics use this path. Run the `document_svg_rasters_` and
  `mermaid_reader_` reader tests.

To upgrade, start from the corresponding published crates and reapply the
local changes. Run `cargo test --release --locked` on Linux with a Vulkan or
other supported WGPU adapter. A software Vulkan adapter also runs the
pixel regression. Check editor and tab menus, hover, the overflow list and
dialogs in a Wayland window after changes to paint order or focus handling.

- The shared Settings view accepts an optional footer below its scrollable
  sidebar navigation. The Stroll settings test checks the position and opens
  the active configuration from the footer.
- The application uses the UI font size as its window rem size and as the shared
  control font size for inputs, searchable select rows, dropdown buttons, and
  popup menu options. The Git comparison integration test covers live changes.
- Editor caret scrolling accepts a pixel inset for anchoring an expanded Git
  hunk, including deleted rows, under the pointer after layout.
- In-window context menus use a leading icon column two logical pixels wider
  than the default menu icon size. The popup integration test checks the
  leading column and label alignment.
- Default inputs and dropdowns are twice the UI font size. Custom
  heights are respected, and fixed-height input groups fit the inner field inside
  the group's border. The popup and Git integration tests check control geometry.
- Settings dropdowns use the shared tooltip overlay to reveal ellipsized values
  and options. The tooltip leaves option clicks available. Font menus can grow
  to fit their labels within the viewport. Run the `tooltips` and `popups`
  integration tests for narrow windows, hover, and selection.
- Resize handles support configurable hit padding and hover delay, scroll
  passthrough, and drag callbacks anchored at the initial press. These options
  let consumers customize a splitter through the existing appearance hook.
  The resize handle tests cover default behavior and opt-in geometry and input.
- The shared Find panel uses the default text field height and UI font-sized
  action icons. Replace adds one aligned row. Multiline input scrolls inside
  the fixed-height field, and narrow views move the match icons into a popover.
  The baseline-aligned case and whole-word SVGs render 2 px larger than the
  UI font size to keep their letterforms readable.
- Selected Find controls derive their icon color and fill from the active
  theme's primary color. The narrow options trigger uses the same styling
  while any match option is enabled.
- Locator's full-text field reuses Find's match controls and narrow options
  popover. The locator variant anchors the popover to the field's trailing
  edge and paints it above the locator dialog. Run
  `cargo test --release --locked --lib workspace::locator` and
  `cargo test --release --locked --lib workspace::find::tests` for both hosts.
- The editor, Git diff, and Markdown reader mount the same Find panel.
  All three targets use Unicode case-insensitive literal matching. The Markdown
  reader counts and navigates every match in rendered text, and the text view
  highlights the first 5,000 results and the active result wherever it occurs.
  The reader tests cover wrapping past the highlight limit and Find with Escape.
- Explicit Find navigation selects the reached match before returning focus to
  the editor. Single Replace resumes after the inserted text so a replacement
  containing the query does not consume the next Replace click. The editor
  editing tests cover both workflows and Unicode matching.
- Plain Enter in the replacement field runs Single Replace. The shared Markdown
  Find panel accepts a seed query from the caller. Stroll's reader handles
  selection and refocus policy. The reader and editor editing tests cover these
  actions.
- Source Find shortcuts navigate relative to the editor selection and reuse a
  retained query without moving focus into the Find panel. Vim Find can update
  the active match and count independently of the caret's selection. In the
  Markdown reader, Vim Find returns focus to the body while the panel stays
  visible. The search field starts its input caret when focused on the first
  frame. Run the `vim_find_keeps_match_count_visible_and_returns_focus`
  headless test to verify the caret paint and focus return.
- Editor Find fills every visible match with the theme's search color and adds
  a thin, contrasting outline to the active match. Text selections use their
  own background. Run `cargo test --release --locked --test vim_caret` for the
  offscreen rendering checks in light and dark themes.
- Vim indentation uses the editor's tab width and hard-tab setting for logical
  lines and display columns in Visual Block. The workspace Vim tests exercise
  counts, motions, undo, and repeat.
- Finishing a Vim edit transaction records the final modal caret for redo.
  Mapped edits and modal history replay clamp collapsed carets to grapheme
  boundaries and keep the block caret on a character when the line has text.
  Modal history replay reveals the caret using the new layout. Replayed
  text-only history puts the caret at the first edit. The workspace Vim and
  LSP tests exercise surround edits, replacements, joins, paste, deletion,
  and quick fixes through undo and redo.
- The editor exposes logical-line indentation for Vim open-line actions and
  shares the Markdown newline continuation with both Enter and Vim `o`.
  Vim macro and dot replay use the editor's Enter action to recompute the
  continuation at the target. Run `cargo test --release --locked --lib workspace::vim`
  for indentation, list continuation, undo, and replay coverage.
- The source editor opts into advanced Find through a pattern compiler shared
  with Locator. The shared Find panel retains match options and a tracked
  selection scope, and uses multiline query and replacement fields for opted-in
  editors. Run `cargo test --release --locked --lib workspace::find::tests` for
  keyboard, replacement, and selection scope coverage.
- Escape in the editor dismisses its built-in Find session after transient
  editor overlays. An explicit Find action requests focus once. Remounting a
  retained Find session restores its query without moving focus from the editor.
  The editor editing and workspace source history tests cover both routes.
- Interactive caret motion and deletion use extended Unicode graphemes across
  rope chunks. Code-editor word commands recognize dots before member names
  while keeping decimal segments intact. The editor editing tests cover both.
- Backward word deletion on a whitespace-only code-editor line removes that
  row up to the previous line's end and keeps the preceding text. It shares the
  line-ending and undo handling with the editor's other deletions.
- CMake uses the shared Tree-sitter highlighter with a query that uses Rust
  Tree-sitter predicates. Run `cargo test --release --locked --test cmake_highlighting`
  to check highlighting in the source editor, Git diff, and Markdown code fences.
- Select dropdowns in dialogs use the owning dialog's paint priority so their
  search field and rows stay visible over the dialog. The Git version comparison
  integration test checks the paint order for both selectors.
- Button dropdown menus use the same owning-dialog priority as Select. The
  Git interactive rebase test clicks an action where the menu overlaps its
  dialog and checks that Reword opens the commit message editor.
- Dialog and AlertDialog default to a fade with up to 4 logical pixels of
  vertical motion. The default theme uses 180 ms in each direction, and
  reduced motion applies the final state immediately. The popup integration
  test checks the painted dialog's travel and timing.
- Select dropdowns open below when there is room for their search field and one
  row. The candidate viewport is limited by the window edge and scrolls under
  the fixed search field. Search results do not affect the side used for
  placement. The shared select and narrow Git comparison integration tests
  cover placement, filtering, and scrolling.
- After input changes, run `cargo test --release --locked --test touchpad_scroll --test smooth_scroll`
  to check logical document offsets and device-pixel paint offsets. Check continuous scrolling
  in documents, editors, and lists in a native Wayland session.
- Explicit content navigation uses GPUI's scroll scheduler with a 140 ms ease-out,
  a bounded arrival segment for long jumps, and an immediate path for reduced
  motion. Editors resolve targets through their display maps. Scrollable
  Markdown and diffs use virtual-list anchors. Markdown probes the target
  row in a prepaint transaction before moving the viewport. The
  `smooth_scroll` integration tests sample intermediate frames and final
  positions.
- Keyboard navigation reuses the active scroll curve when the target stays
  at a document boundary. New same-direction targets carry forward the
  current velocity and come to rest without overshooting. Isolated presses
  retain the 140 ms ease-out. Run `cargo test --release --locked --test
  keyboard_scroll` for the numerical line and page key traces.
- Wayland IME edits retain the last submitted candidate rectangle until GPUI
  lays out the updated text. The platform tests cover deferred updates and
  protocol rectangle deduplication. For native verification, compose across
  a wrap boundary near the end of a long file and check that the rectangle
  does not alternate between rows in a `WAYLAND_DEBUG=client` trace.
- Fold candidates are remapped through edits and replaced when the background
  highlighter publishes its completed parse. The editor editing integration test
  checks candidate continuity, line remapping, and removal.
- Pointer-triggered diagnostics and documentation share a 300 ms reveal delay.
  The editor requests documentation halfway through the delay and adds late
  results to the same popup, including while its Quick Fix menu is open.
  Moving to another symbol resets the timer, including within a shared
  diagnostic range. Clicking Quick Fix or the inline lightbulb, or using the
  Code Actions shortcut, opens the menu immediately.
  Explicit diagnostic presentation replaces a pending pointer hover immediately.
  The popup integration tests cover timing, cancellation, and scrolling.
- Pending hover requests are dropped when the pointer leaves the text hitbox,
  and responses are checked against the visible anchor. The popup takes over
  pointer tracking after its first paint, including for diagnostic-only content
  and while documentation is loading.
- Workspace and Git diff editor popups use current-frame text viewport bounds
  for vertical placement. Hover keeps its window-based height limit and uses
  the available editor space to stay within the viewport. Pinned diff file
  headers block pointer input to covered code while passing wheel events
  through. Run the `editor_popup_bounds` integration tests and the Git diff
  pinned-header hover test.
- Interactive code editor edits reveal the caret with minimal scrolling before shaping the
  viewport. Programmatic replacements and history replay use the existing caret-follow margin.
  Mapped edit transactions support both endpoint and range callbacks. Range
  callbacks can preserve the original selection and its direction at insertion boundaries.
  Removing inline Git deleted rows keeps the visible source anchored. The workspace
  opts its source editor into whole-line clipboard actions for collapsed selections.
  Clipboard metadata distinguishes whole lines from ordinary text, and multi-line
  cuts and pastes use the shared undo transaction. Run
  `cargo test --release --locked --test editor_editing` and
  `cargo test --release --locked --lib editing_below_an_inline_hunk` for coverage.
- Caret-anchored editor popups use intrinsic layout so short signatures size to
  their content and viewport caps apply to long signatures. The workspace
  signature-help and popup integration tests verify the rendered bounds.
- Source editor Up and Down reach the document edges when no visual row remains
  in that direction. The editor editing integration tests verify the boundary
  behavior and column preservation when moving between rows.
- Keyboard navigation can reveal an offscreen caret in either direction using
  the shared scroll animation. The workspace Vim restore test covers the first
  `j` and `k` when the saved caret is outside the saved viewport.
- Source editors opt into deleting, duplicating, moving and commenting logical lines.
  Commands merge overlapping or adjacent line selections and use a single undo transaction.
  The language provider supplies built-in comment markers. Language extensions can supply
  their own through `comments.lineComment`. The editor editing integration tests exercise the
  shortcuts, selection tracking, line endings and the interactive scroll policy.
- The Linux text backend converts high-precision vertical glyph phases to Swash's
  upward outline axis. Run `cargo test --release --locked --test text_rendering`
  to verify quarter-pixel glyph motion across whole pixels at 100% and 125% scale
  with grayscale and LCD masks.
- The code editor can append items to its built-in context menu. The workspace uses this hook
  for Find References. Run `cargo test --release --locked --lib find_references` to check that
  the built-in items and the appended action share the same menu and editor focus.
- Native menus can append another menu's items in order. The Git diff uses this to place
  Open in Editor before the built-in items. Popup menu separators have a debug selector
  used by the Git navigation tests to check the staging and restore group.
  Run `cargo test --release --locked --lib navigation_render_tests` for coverage.
- Rebuilding a popup menu keeps an open submenu selected when the rebuilt menu
  reuses its entity. This keeps Git's Copy Commit submenu open when Cherry-pick
  becomes available. Run `cargo test --release --locked --test popups` for coverage.
- The workspace editor opts into a navigable overview ruler that mirrors gutter decorations
  and diagnostics in 3 px lanes. The vertical track resolves clicks by height and uses the
  painted lanes to disambiguate overlapping markers, falling back to the track halves
  outside the marks. Mirrored fallback decorations paint underneath ordinary marks
  and yield to them on clicks in the same lane. A press over a mark can still start a thumb drag.
  Run `cargo test --release --locked --test scrollbars` for paint and mouse interaction coverage.
- The workspace editor opts into a 16 px Git gutter, including its gap before the line numbers.
  Actionable marks use the entire strip for hit testing and animate their painted width from
  5 px to 12 px with a fixed 1 px stroke for outlines. Line numbers and text keep their positions.
  Stroll selects outlined marks for staged hunks, including expanded hunks.
  Run `cargo test --release --locked --test scrollbars interactive_editor_gutter` for coverage.
  Gutter decorations independently opt into fallback placement, hover text, and exclusion from
  the overview ruler. The renderer clips fallback paint and hit targets against ordinary marks,
  including outlined marks, using the same display geometry for collapsed and expanded rows.
  Run `cargo test --release --locked --test scrollbars` and
  `cargo test --release --locked --lib commit_markers` for coverage.
- Expanded gutter hunks can render an overlay whenever they intersect the viewport.
  The renderer reports hover state to the callback and clips the overlay to the
  editor without reserving a row. The hover-only callback remains available.
  Run `cargo test --release --locked --lib hunk_toolbar` and
  `cargo test --release --locked --lib commit_markers` for coverage.
- The Git review generates draft worktree patches in `src/git/changes.rs` and
  passes them to the shared diff parser. Run
  `cargo test --release --locked --lib custom_workspace_diff_edits` to verify
  drafts, undo, and save against a selected comparison base.
- Silent text replacements in projected editors with a history handler remap
  every selection. Run `cargo test --release --locked --lib pending_diff_`
  to verify continued typing after undo and redo before the Git patch refreshes.
- To verify presentation feedback in a native Wayland session, set
  `STROLL_FRAME_TIMINGS=1` and check `wayland_submit`,
  `wayland_present_return`, `wayland_callback`, and the compositor's
  `wayland_presentation` entries.
- After image upload changes, run `cargo test --release --locked --test documents`
  to check atlas dimensions for inline thumbnails and full-resolution previews.
- Run `cargo test --release --locked --test images` on Linux for a GPU pixel comparison
  of the two image sampling modes. Check a magnified pixel-art image on DirectX and
  Metal to verify that only nearest-neighbor rendering preserves hard pixel edges.
- The shared Switch uses a 34 × 20 px track and a 16 px thumb with a 2 px inset at its
  default size. The default light and dark themes use a white, softly shadowed thumb. Run
  `cargo test --release --locked --test switch` to check the track and thumb geometry
  in both themes. Set `STROLL_SWITCH_SCREENSHOTS` to capture both states offscreen.
- Run `cargo test --release --locked --test popups editor_hover_appends_documentation_to_web_diagnostics`
  to check that diagnostics, code actions, previews, and documentation share
  the same editor surface, and that the pointer can cross into diagnostics
  with or without Quick Fix or pending documentation. Set `STROLL_ACTION_SCREENSHOTS`
  to capture both themes with 14 px pencil and preview icons. The workspace language action
  tests check the 22 × 22 px hit areas for the inline bulb and preview button,
  equal top, bottom, and right insets for the preview button in a single-line row,
  draft edits, and grouped undo and redo.
  Current-line probes use the same request trigger as the explicitly opened menu.
- Atomic editor batches accept a selection offset mapper and record the results
  alongside the original selections for undo and redo.
  Run `cargo test --release --locked --lib language_actions` to verify code
  actions, grouped rename, and a formatting edit distant from the selection.
- The editor exposes current-frame line-end space and the shaped text baseline of
  the cursor's final wrapped row for paint-only line decorations. Interactive tooltips can restart their delay on pointer
  motion, hold while the pointer is over the popup, and position within an editor viewport.
  Run `cargo test --release --locked editor_blame` for first-frame scrolling and baseline alignment,
  pending edits, hover timing, popup handoff, and clipboard actions.
- The editor can reveal a caret with context once the target row has been wrapped and
  laid out. Inline hunk jumps can anchor to the virtual deletion block. The workspace
  definition jump test covers a newly opened buffer, soft wrapping, and EOF.
- Both halves of a split button use the same standard height, including custom pixel sizes.
  Run `cargo test --release --locked --lib git_push_reviews_edits_to_the_destination`
  to check the split control in the Git toolbar.
- Managed tooltips use their trigger's deferred layer, including triggers in custom panels and
  nested popups. Changing dialogs clears tooltips from the previous surface. Custom anchored
  popups can use the same focus-based priority as dropdowns. Run
  `cargo test --release --locked --test tooltips` for placement, timing, and paint order.
- Position-based hit tests during paint use the current frame's hitboxes. Git diff hunk controls
  use this to honor overlays that obscure their viewport. Run
  `cargo test --release --locked --lib git_diff_hunk_hover_respects_management_and_locator_overlays`.
- Mouse-triggered tooltips and editor hovers validate their original target after layout.
  A target moved under a stationary pointer waits for a pointer move. The release tests
  `editor_hover_waits_for_pointer_motion_after_scrolling` and
  `commit_preview_waits_for_pointer_motion_after_scrolling` cover this behavior.
- Markdown link previews wait for 300 ms of pointer rest, validate the link
  against the current frame, and leave the document's pointer hit targets
  available. Text links anchor to the visible row under the pointer, including
  in wrapped paragraphs. The shared tooltip overlay waits for document link
  content before placing the panel and fades it in at its measured position.
  Leaving the link during loading cancels the pending preview.
  Run `cargo test --release --locked --test documents` to check
  pointer timing, switching destinations, and first-frame placement beside a
  wrapped link row.
- Client-decorated roots paint their background under the frame border and use
  concentric content corners to prevent a transparent seam. Check the frame
  and its content against a contrasting background in a native Wayland window.
- Dialog dimming follows the client frame and its per-corner radii throughout opening and
  closing. It leaves the shadow padding untouched. Run
  `cargo test --release --locked --test ui_scale` for the offscreen coverage at fractional scale.
- Linux client decorations use a wider, downward-biased shadow based on Darkly's
  window shadow. The surface reserves enough space for the shadow to fade out,
  and application zoom preserves its native extent. Run
  `cargo test --release --locked --test ui_scale` for the offscreen shadow check.
- The default small and extra-small text tiers use 12 logical pixels.
  Control size presets retain their dimensions and explicit text sizes remain
  available for compact badges. The text rendering tests cover both tiers
  and an explicit smaller font size.
- After overlay compositing changes, run `cargo test --release --locked --test popups`.
  The pixel tests compare partial updates with full-window repaints and cover rounded
  table corners drawn as vector paths, disjoint repaint regions, overlay fade-out, and
  translucent popup arrow joins at multiple scales. Commit preview tests also verify the
  shared Popover material at the viewport edge, animated Tooltip entry and exit, and pointer pass-through.
  Also check scrolling inside and outside overlays in a native Wayland session.
- The wgpu backdrop filter preserves the opacity of the underlying scene when
  sampling transparent window shadows. The popup pixel regression uses a
  transparent render target to check that an opaque edge keeps its color and
  alpha beside a transparent margin.
- On Windows, run `cargo test --release --locked --test popups --test smooth_scroll`
  in a desktop session to exercise DirectX readback and mouse wheel interpolation.
- Run `cargo test --release --locked --lib staging_keeps_the_diff_viewport_and_checkbox_colors`
  to compare the staging frames and verify that source lines and the file tree stay in place.
  Set `STROLL_GIT_SCREENSHOTS` to save these frames as PNG files.

- Run `cargo test --release --locked --lib partial_stage` to verify staged and
  unstaged layer transitions and restoration after window activation. The
  split-view case saves PNGs when `STROLL_GIT_SCREENSHOTS` is set.
- Run `cargo test --release --locked --lib cold_bottom_probe -- --ignored --nocapture`
  to exercise the projected editor at the end of a large diff.

- Run `cargo test --release --locked --test checkbox` and
  `cargo test --release --locked --lib document_list_switches_and_restores_by_worktree`
  to verify that release tests can read element bounds.

- The settings component takes an instance-level text size for headings,
  labels, and controls. Its default is 13.5 px, with 12 px descriptions.
  Accordion chevrons follow the component's size preset.
  Search and field controls keep their size presets, and the number input
  passes typography overrides to its editable text. The settings typography
  test checks the instance font size and label and description line heights.
- Resettable settings pages reserve space in the title row for the page reset
  button, keeping the title and the content below it in place. Run `cargo test
  --release --locked --lib page_reset_keeps_settings_title_and_content_in_place`
  to check the layout when toggling a setting and clicking reset.

- Run `cargo test --release --locked --lib editor_renders_web_theme_decorations_in_light_and_dark`
  on Linux to verify semantic underline patterns, strikethrough, and diagnostic
  precedence in the editor's rendered scene. Set `STROLL_THEME_SCREENSHOTS`
  to a directory to save both appearances.

- Run `cargo test --release --locked --test popups editor_hover_appends_documentation_to_web_diagnostics`
  to verify overlapping diagnostic order, gradient tokens, and asynchronous documentation in
  the same hover surface. Set `STROLL_DIAGNOSTIC_SCREENSHOTS` to save light and dark images.

- Run `cargo test --release --locked --lib persistent_edit_history` to verify edit and redo snapshots across app restarts, including shared multi-file transactions.

- The shared hover provider can publish additional documentation after the
  original response. The existing popover keeps its anchor, scroll position and
  motion when the update arrives. Paired Markdown paragraphs use the shared text
  renderer and wrap independently. Run
  `cargo test --release --locked --test popups editor_hover_enrichment` to
  verify the delayed update, layout and cancellation.
- The shared hover surface measures its scroll body at the final width, so the
  popup grows when a translated paragraph wraps. Run
  `cargo test --release --locked --test hover_font hover_grows_when_translated_documentation_wraps`
  to verify that the translated paragraph fits inside the popup.
- Paired hover paragraphs preserve the editor's code font. Applications can
  set `Theme::hover_inline_code_size` to override the default inline code
  scaling. Translated Markdown and plaintext use a shade close to the main
  foreground. Run `cargo test --release --locked --test hover_font` to verify
  the rendered font families, sizes, and prose weight.
- Markdown file links in hover documentation use the editor's existing
  show-document hook. Web links keep their default URL behavior. Run
  `cargo test --release --locked --lib hover_source_links_use_workspace_navigation`
  to verify link clicks, source positions, and navigation history.
- Caret-triggered hover shows matching diagnostics immediately and adds
  documentation from the shared hover provider when available. Escape dismisses
  both hover triggers and cancels pending documentation. A dismissed pointer
  target can reopen after the pointer leaves it. Test with
  `cargo test --release --locked --lib vim_k_shows_diagnostics_without_hover_documentation`
  and `cargo test --release --locked --test popups escape_dismisses_editor_hover`.
- The editor that owns a documentation popup defers hover retargeting during
  pointer handoff from the symbol. The documentation uses the shared clipboard
  button to copy the original LSP text, preserving Markdown and literal
  plaintext. The button floats in the top-right corner while the body scrolls. Documentation has 12 px padding on each side. Run
  `cargo test --release --locked --test popups lsp_hover_stays_open`
  to verify pointer handoff across editors, selection, clipboard content, and
  dismissal. The `editor_popup_bounds` integration tests also verify that the
  button remains clickable after scrolling.
- The LSP hover fits its horizontal position and width to the content area of
  client-decorated windows. Run `cargo test --release --locked --test editor_popup_bounds
  lsp_hover_fits_inside_the_visible_frame_at_the_right_edge` to check placement
  in a narrow client-decorated window.

- Tab accepts the selected item in the shared editor completion menu through
  the same edit path as Enter. With no list candidate it retains inline
  completion and indentation. Candidate rows use completion kind icons and
  separately truncate the label and detail. Run
  `cargo test --release --locked workspace_completion` for the workspace
  fixture and `cargo test --release --locked --test popups completion_popup`
  for offscreen geometry and selection coverage. Set
  `STROLL_COMPLETION_SCREENSHOTS` to save the popup screenshots.
  Candidate text and kind icons use the current editor font size minus 0.5 px.
  The list stays visible when typing extends its query and keeps the selected
  candidate when it survives the refresh. The list alone determines its
  initial side and size, keeps its side for the session, and resizes from
  the edge nearest the caret. Documentation aligns to that edge when
  alongside the list and uses remaining space beyond the list when stacked.
  The session closes if the caret leaves the editor viewport or the retained
  side can no longer fit a row. A close followed by a reopen before the
  next render also chooses a fresh side. The menu
  validates the document and menu revisions before applying a candidate's edits.
  A single backward deletion also reports the removed text to the completion
  provider so it can request candidates for a shortened member name.

- External TextMate highlighters retain syntax styles outside edited lines
  and shift their byte ranges while background tokenization runs. The
  tokenizer checkpoints the grammar at line boundaries, reuses unchanged
  blocks once their input state matches, and indexes captures by byte range
  for viewport queries. Run `cargo test --release --locked --lib textmate_`
  to verify multiline state in large files and comment styles across edits.

- C++ overload names use function captures, and primitive type captures
  recover after declaration macros. Boolean literals `true` and `false` use
  the existing `boolean` capture. The editor maps unaffected semantic token
  ranges and inlay rows through edits while refreshes are pending. Run
  `cargo test --release --locked cpp_highlights_survive_delayed_semantic_responses`
  and `cargo test --release --locked inlay_hints` to verify paint, wrapping,
  projected diff hints, and stale language-service responses.
  Inlay hints use the light weight of the current editor font. The light and
  dark editor theme captures include a rendered hint.

- Interactive edits remap surviving diagnostics using the editor's tracked range
  logic, including partial deletions. An open diagnostic hover follows its
  remapped target and reconciles the current diagnostic set after layout. Run
  `cargo test --release --locked --test editor_editing edits_track_surviving_diagnostics_until_the_next_reply`
  and `cargo test --release --locked --test popups open_diagnostic_updates_in_place_after_an_edit`
  to verify range and popup updates. The workspace
  `editor_annotations_handle_delayed_out_of_order_and_empty_results` test controls
  LSP replies. With clangd installed, run
  `cargo test --release --locked --lib local_cpp_diagnostics_and_highlights_stay_visible_during_edits -- --ignored`
  for frame checks during timed backspace and restore sequences in workspace and
  standalone windows.

- To prevent edit-time flicker during typing, IME preedit, formatting, and
  transient syntax errors: `WrapMap::on_text_changed` remaps same-line and
  multi-line inlay hint anchors across unaffected segments while `InlayHints`
  settles empty removals for 200 ms; IME preedit pauses LSP requests via
  `pause_language_features_for_ime` without wiping semantic tokens and supplies
  incremental `InputEdit` spans; `TreeSitterInputHighlighter` tries a 2 ms
  synchronous incremental parse fast path; semantic token reconciliation keeps
  untouched-line tokens when a broken parse omits them and schedules a 250 ms
  error-free confirmation re-fetch; `CodeActionProbe` tracks availability by row;
  completion keeps active items open on Backspace, locally filters during
  pending refreshes, and preserves the active `selection_session`. Run
  `cargo test --release --locked cpp_semantic_tokens_survive_ime_and_broken_parse`,
  `cargo test --release --locked editor_anti_flicker_inlay_diagnostics_actions_and_completion`,
  and `cargo test --release --locked --lib workspace_cpp_test_file_workflow_with_clangd -- --ignored`
  to verify.

- The shared caret-anchored popup can prefer the space above the caret. The
  workspace uses this placement for LSP signature help and hides the hint while
  the completion or code-action menu is open. The workspace caret-hint test
  exercises the shared popup in a headless window.

- The file clipboard item uses the existing paths and text entries and carries
  the cut action alongside them. Wayland translates those entries to and from
  URI lists and the KDE and GNOME file clipboard formats. The Windows backend
  translates them to and from CF_HDROP and Preferred DropEffect. The format
  tests cover URI round trips and the Windows wide path list. See
  [file tree desktop integration](../docs/workspace-file-operations.md) for
  the native round-trip checks.

- Wayland file drags offer copy and reuse in-process paths when the source
  reenters the client, so an immediate drop can restore the original GPUI
  payload without waiting on the transfer pipe. The X11 XDND source serves
  URI lists, negotiates copy with the target, and releases its selection on
  completion or cancellation. The X11 backend advertises XDND awareness with
  the protocol's predefined ATOM type, including for a drop back on the source
  window. Windows uses a Shell data object with CF_HDROP
  and posts the drag start so the OLE loop runs after the GPUI input callback.
  The GPUI promotion test covers restoring the source payload. Linux URI tests
  cover encoding and the Windows file-drag test checks the COM data format.
  See [native drag validation](../docs/workspace-file-operations.md#verification).

- Incoming file offers carry deferred delivery through GPUI to the drop target.
  Windows reads Unicode Shell file descriptors and their streams or memory
  contents. AppKit accepts file URLs and file promises. The Linux backends
  handle the XDG File Transfer Portal and Ark extraction. Ark receives the
  literal absolute directory path used by KIO. XDND also supports the local
  X Direct Save path. XDND prioritizes file URI offers over
  plain text. The workspace transfer test covers staged imports, cancellation,
  and handing a selected local directory to an extraction source. Win32 and
  AppKit acknowledge a drop after the target accepts it and deferred receipt
  starts. Windows rewinds transferred streams and checks the payload length.

### Markdown headings and reader scrolling

- Markdown readers can provide a context menu for rendered headings using each
  heading's source byte offset. The same callback receives link and image
  targets within a heading, so Stroll can show their actions alongside the
  heading copy actions in one popup. Run
  `cargo test --release --locked --lib heading_context_menu` for heading menu
  and clipboard coverage.

- Markdown readers can opt into a left rule fitted to the painted contents of
  blockquotes. Stroll uses the same GPUI rule for GitHub alert surfaces, with
  paragraph spacing outside the rule. The surface marker parser also supplies
  the body offsets for document translation. Run
  `cargo test --release --locked --lib markdown_alerts` for source mapping,
  theme colors, and offscreen rule alignment.

- Stroll's alerts accept an inline title after the type marker. The native
  text view keeps the title and body as separate source-backed paragraphs so
  links, search, selection, and source copy use the normal Markdown paths.
  The `markdown_alerts` and `markdown_preview_find` tests cover these paths.

- The Markdown highlight query exposes separate captures for heading text and
  heading markers so code themes can style them independently. Markdown
  source editors and projected Git diffs can query Tree-sitter captures in
  long-line viewport slices. Source, preview, and diffs resolve fenced
  languages case-insensitively and share workspace TextMate aliases. Patch
  detection also recognizes `.mdown` and `.mkd`. Git review can use prepared
  hunk styles when a Markdown or TextMate snapshot is unavailable. Run the
  `markdown_long_paragraph_keeps_highlights_in_scrolled_wrap_rows` unit test
  and the `markdown_highlighting`, `bash_highlighting`, and
  `cmake_highlighting` integration tests.
- Scrollable Markdown text views can align a rendered range below the top edge.
  GPUI lists can reserve half a viewport after the last item and extend that
  space to preserve an explicit position near the end.
- Scrollable Markdown text views can also report the source byte and signed
  viewport inset of the top painted text line. Restoring that source byte
  resolves it against the new line layout after typography or width changes.

- The reader uses deferred GPUI image sources. Layout can measure a cached
  image, and only a paint within the viewport starts a pending load. Markdown
  image-only paragraphs and inline images share intrinsic sizing, explicit
  HTML dimensions, fitted paragraph width, and alternate text on failure.
  Images without explicit dimensions use at most one device pixel per raster
  pixel, including on high-DPI displays. Image-only paragraphs center each
  image horizontally within the available column width.
  Run `cargo test --release --locked --test documents` for reader layout and
  rendering coverage.

- macOS precise wheels without native gesture or momentum phases use the existing
  wheel interpolator in pixel units. Native gestures and AppKit momentum remain
  direct, and disabling smooth scrolling cancels any previous wheel tail when
  the next packet arrives. Editors, divs, virtual lists, scroll masks, and
  document wrappers share this policy without adding a synthetic fling.
  Run `cargo test --release --locked --test smooth_scroll` on macOS, Linux,
  or Windows for viewport, captured wheel replay, reversal, boundary, and input
  handoff coverage. Run `cargo test --release --locked -p gpui-pre-macos --lib events::scroll_tests`
  on macOS for native phase classification. The `scroll_probe` example logs
  native input classifications and frame CPU timings for manual verification.

- Markdown fragment navigation can reveal visible elements with an explicit HTML
  `id`, including cells within a table. HTML tables retain their row groups
  and header cells. Headerless HTML tables use body row styling throughout.
  The reader, source history, and `documents` tests cover these paths and
  the existing GFM header styling.

- Successive animated text reveals use the shared list navigation retargeting
  path so a new Markdown anchor keeps the current scroll velocity. Direct
  scroll input cancels a reveal in its own list region, leaving reveals in
  sibling panes in motion. Instant and enclosing-view reveals still cancel
  navigation before applying their positions. A new position request cannot
  inherit a canceled reveal's list region. Run
  `cargo test --release --locked --test smooth_scroll` for input isolation and
  `cargo test --release --locked --lib markdown_split_scroll` for continuous
  anchor motion and input handoff coverage.

- Completed Markdown task items inherit the body text color. The `documents`
  integration test compares the painted text colors of both task states.

- Markdown task lists and table task cells use the same indicator as form and
  Git staging checkboxes. The box follows the surrounding text size and
  baseline, with a filled accent for checked and mixed states. Staging hover
  applies to the full hit area and only changes the indicator border and outer
  outline. Checkbox alignment uses the magnitude of font descent to match
  shaped text on platforms that expose descent as a negative coordinate.
  Run `cargo test --release --locked --test checkbox` and the
  `markdown_list_and_table_checkboxes_follow_document_typography` and
  `stage_slot_covers_the_cell_and_hands_clicks_to_staging` library tests.

### Mermaid rendering

Document SVGs and generated Mermaid diagrams take their default and generic
font families from the reader. For missing glyphs, the SVG resolver looks up
the face chosen by GPUI's native text system by PostScript name. The existing
SVG fallback still handles faces absent from the SVG font database and
prefers weight-matched faces for Han characters and ideographic punctuation.
Emoji keep their own fallback. Run `document_svg_rasters_follow_ui_fonts_offscreen`
to verify live font changes, including the Chinese fallback and an authored
SVG family, and `mermaid_reader_renders_light_and_dark_offscreen` for the
Chinese diagram fixture.

`merman-render-0.9.3` is the published renderer with an opt-in reader presentation
for ELK flowcharts. Decision nodes become rounded rectangles before layout.
Labels with explicit line breaks share a per-node wrap width across ELK
measurement, SVG emission, view bounds, and edge intersections. ELK reserves
space for native SVG label text and its capsule before routing. For desktop
state diagrams, transition labels use a shared wrap width in layout and SVG
emission. Layout reserves room for each label row and for rasterizer font
differences. Desktop state transitions omit the path segments inside their
label bounds and draw transparent labels. Desktop ELK flowcharts likewise
omit edge segments inside their label bounds, with the capsule painted over
the resulting gap. The SVG postprocessor can check
the render deadline. Upstream licenses and third-party
notices are included. Run the `mermaid` library tests and the `documents` and
`smooth_scroll` integration tests.

The text measurement counter uses `AtomicU64::try_update` to avoid the
`fetch_update` deprecation in Rust 1.99. The `measurement_count_saturates`
unit test covers the counter at its upper bound.


- Notification dismissal callbacks can distinguish an explicit close from
  expiration and programmatic removal. The workspace toast test exercises
  both closure paths.

- Wayland `XDPEventSource` releases its `WaylandClientState` borrow before
  notifying windows of appearance or button-layout changes, and
  `WaylandConnection::active_window` borrows the client state immutably so
  re-entrant platform queries during callbacks do not panic.

### Large-file & ultra-long-line editor optimizations (`gpui-pre-0.3.12`, `gpui-base-0.9.1`)

- **`gpui-pre-0.3.12` (`text_system/line.rs`)**: `paint_line` adds an early horizontal right-clip break for unwrapped, left-aligned monotonic LTR glyph runs once a glyph origin crosses `clip.right()` past the first glyph, preserving zero-advance glyph behavior while cutting paint cost on wide lines.
- **`gpui-base-0.9.1` (`input/editor/display_map/fold_map.rs`)**: `set_folded`, `is_folded_at`, and `is_fold_candidate` use `binary_search_by_key` instead of linear scans over fold ranges.
- **`gpui-base-0.9.1` (`input/editor/display_map/text_wrapper.rs`, `wrap_map.rs`, `display_map.rs`)**:
  - `TextWrapper` adds an `unwrapped_identity` fast path when `wrap_width` is `None` and lines are clean/unwrapped, skipping `SumTree<LineItem>` construction on initial load, returning `Cow<'_, LineItem>` from `line()` / `iter_lines()`, and accepting a precomputed `(longest_row, len)` hint (`default_file_text_with_longest`).
  - Wrapped layout adds `fast_monospace_ascii_wrap` (zero HarfBuzz calls per wrap boundary for long monospace ASCII lines above 512 bytes), `measured_wrap_chunked` for long non-ASCII lines above 8 KiB, and `IndentAdjustment::NoIndent` / single-pass wrapping when `WrappingIndent::None`.
  - `LineLayout` supports `first_subrow` / `total_subrows` visual-row slicing and `window_byte_range` / `window_x_offset` / `estimated_cell_width` / `full_line_width` horizontal viewport windowing across hit-testing, caret positioning, selection quads, and painting.
- **`gpui-base-0.9.1` (`input/base/element.rs`, `state.rs`, `editor/highlighting.rs`)**:
  - `element.rs` windows unwrapped lines longer than 4,096 bytes around the horizontal viewport (with cursor-follow preview so frame 1 wraps the caret without flashing blank), slices huge wrapped lines (> 64 subrows) to visible visual rows, bounds highlighting and decoration composition to active slices, skips redundant `LongestLineKey` full-line shaping on long lines, and uses a compact `Vec<(ShapedLine, usize)>` for line numbers.
  - `InputHighlighter` exposes `supports_long_lines()` (default `false`); `InputBaseState` adds `default_file_text_with_longest` and `replace_file_rope` and re-exports `ropey::{LineType, RopeBuilder}`.
- **`gpui-base-0.9.1` (`input/editor/search.rs`)**: `SearchMatcher::update_cursor_by_offset` uses `partition_point`, `AhoCorasick` streams over `Rope` via `RopeSliceReader` without `to_string()`, `CompiledSearch` is `Arc + Send + Sync` with optional `scan_rope`/`expand_rope` hooks, and buffers larger than 64 KiB run search on `cx.background_executor()` with generation cancellation while smaller buffers stay synchronous.

### Multi-block inline line backgrounds, overlays, and virtual lines (`gpui-base-0.9.1`, `gpui-component-0.9.1`)

- **`gpui-base-0.9.1` (`input/editor/decorations.rs`, `input/base/state.rs`, `input/base/element.rs`, `input/mod.rs`)**:
  - `LineBackground` (`set_line_backgrounds` / `clear_line_backgrounds`) paints full-width row tints over clamped 0-based half-open buffer line ranges (`start_row..end_row`), spanning soft-wrapped rows and restoring tints over the line-number gutter while staying behind selections, diagnostics, and text.
  - `LineOverlay` (`set_line_overlays` / `clear_line_overlays`) prepaints and paints line-anchored overlays spanning `text_left..viewport.right()` at `line_height`, evaluated only when `anchor_row..block_end_row` intersects the viewport, with optional sticky pinning clamped to `row_viewport.top().min(block_bottom - line_height)` (using matching `row_viewport.top()` clipping during paint so scrolled text cannot peek above the pinned bar) and post-listener hit/paint ordering so interactive buttons do not move the editor caret or trigger text drag selection.
  - `VirtualLineSection` (`set_virtual_lines` / `clear_virtual_lines`) inserts multiple read-only wrapped virtual line sections above 0-based buffer lines without emitting gutter action marks or interfering with `GutterHunk`.
- **`gpui-component-0.9.1` (`input/mod.rs`)**: Re-exports `LineBackground`, `LineOverlay`, and `VirtualLineSection`.
- **Verification**: `cargo check --release --locked -p gpui-base -p gpui-component` and the `test_line_backgrounds_soft_wrap_and_bounds_clamping`, `test_line_overlay_anchor_and_sticky_clamping`, and `test_line_overlay_button_click_does_not_move_caret_or_select` headless tests in `gpui-base::input::base::state::tests`.
