# DiskDiff — Three Visual Design Directions

> **Provenance:** produced 2026-12-12 by Kimi K3.1 Pro (via OpenCode, read-only) at the user's
> request, as a brainstorm proposal of a few design options. Assembled from the agent's chunked
> emission; sentence closures at emission boundaries are the curator's. **Direction selected:
> Option 1 — Graphite Instrument** (recorded as D1 in `dev-docs/DECISIONS.md`; see also
> `plans/MASTER_PLAN.md` rule 7). This file remains the full three-option record.

**Date:** 2026-12-12
**Status:** Design brainstorm only
**Design target:** A dark, calm, native macOS precision instrument: friendly enough for a first-time user, rigorous enough to trust with filesystem analysis and deletion decisions.

## Shared product contract

All three directions preserve these interaction and honesty rules:

- **The list remains the workhorse.** It receives most of the window area and uses virtualized, stable rows. When only a result window is loaded, the status explicitly says `Top 500 of 1,024,441 matching entries`; it never implies that the visible top-N is the entire result set.
- **The time-window pill never disappears or moves.** With no baseline, it reads `Created · Last 7 days ▾` and drives "what's new." With a valid comparison, it reads `Since 5 Dec 2026 ▾` and drives every historical view. Cold start shows no Δ/rate/cause columns, zero placeholders, or growth language.
- **The signature card answers rather than decorates.** "What changed" contains net change, baseline and current scan dates, size basis, completeness/exclusions, the three largest causes with `responsible for X%`, and expandable gross added/reclaimed detail. No donut, gauge, or deletion promise.
- **Provenance is visible, not buried in a tooltip.** A concise line above the list reads, for example:
  `12 Dec 2026 scan vs 5 Dec 2026 baseline · On disk · Complete · 3 exclusion classes · Explain`
- **Byte display is unambiguous.** The default column is headed `On disk`. Logical size remains available in detail and Explain. Sparse-looking items show `1.4 GiB used of 20 GiB logical`, with exact integer bytes in detail. Approximate badges describe scan quality or mtime fallback—not ordinary unit rounding.
- **Hide likely-junk is always visible and labeled with its state.** Aggregate/card views default it on; list/search default it off. It never disappears into an overflow menu.
- **Meaning never depends on color.** Growth uses `↑` and an explicit positive sign; reclaimed uses `↓`, a negative delta, and the word `reclaimed` where space permits. Approximate uses `≈ Approximate`; stale uses a clock symbol and `Stale`. VoiceOver speaks the full meaning, units, sign, baseline, and state.
- **The future treemap has list parity.** It consumes the same query and provenance, and every tile has an equivalent keyboard- and VoiceOver-accessible list result.
- **SwiftUI remains presentation-only.** Colors, typography, formatting, and interaction state consume engine-supplied facts; they never encode scan, diff, attribution, or safety logic in the view layer.

---

## Option 1 — Graphite Instrument

**Pitch:** A calm professional Mac utility in which provenance is part of the chrome, not an advanced-mode afterthought.

### 1. Visual character

Neutral graphite, precise typography, restrained blue focus color, and generous empty space around a small number of meaningful figures. It should feel closer to a well-designed measurement device than a cleanup app or terminal emulator.

The main composition is a narrow source sidebar, a unified toolbar with the global window pill centered, one compact signature card, and a large uninterrupted list.

### 2. Type system

| Role | Font and treatment |
|---|---|
| Primary UI | **SF Pro Text**, 13 pt Regular; 13 pt Medium for active controls |
| Secondary labels | **SF Pro Text**, 11 pt Regular; sentence case, never all caps |
| Section headings | **SF Pro Display**, 20 pt Semibold |
| "What changed" heading | **SF Pro Display**, 28 pt Semibold |
| Hero net delta | **SF Mono**, 34 pt Semibold; unit reduced to 18 pt Medium |
| Sizes, deltas, rates, responsibility percentages | **SF Mono**, 12 pt Medium, right-aligned |
| Dates and entry counts | **SF Pro Text**, 12 pt Regular with monospaced digits |
| Paths | **SF Pro Text**, 12 pt Regular in secondary text; middle truncation |

Numeric columns have fixed widths: 112 pt for size, 120 pt for Δ, 108 pt for rate, and 88 pt for responsibility. Values and units stay together with nonbreaking spaces. Streaming results must not cause horizontal digit jitter.

Explanatory copy uses plain language: `What changed`, `Why this number can differ from Finder`, and `Created approximately`—never `snapshot differential` or `temporal provenance`.

### 3. Palette

| Token | Hex | Contrast against base |
|---|---:|---:|
| Window background | `#111316` | — |
| Elevated surface 1 — card/sidebar | `#191C20` | — |
| Elevated surface 2 — menus/inspector | `#22262B` | — |
| Hairline | `#343A42` | 1.62:1; decorative separation only |
| Primary text | `#F2F4F7` | 16.89:1; target ≥15:1 |
| Secondary text | `#B8BEC8` | 9.96:1; target ≥9:1 |
| Tertiary text | `#8B939F` | 6.00:1; target ≥4.5:1 |
| Interaction accent | `#7CB7FF` | 8.93:1 |

Semantic colors:

- **Growth:** `#FF9B8A` coral, always paired with `↑ +…`.
- **Reclaimed:** `#72D6B2` mint, always paired with `↓ −…` and `reclaimed`.
- **Approximate:** `#E7C46A` amber, paired with `≈ Approximate`.
- **Stale:** `#A7AEBB` cool gray, paired with a clock icon and `Stale`.

No semantic color is used as a full-row background. Approximate and stale badges use surface 2 behind the text, not translucent yellow or gray washes over the whole card.

### 4. Density and spacing

- **List rows:** 30 pt; single-line cells, no zebra striping and no vertical gridlines.
- **Row separation:** 1 px hairlines at reduced opacity; full-strength hairlines only between major regions.
- **Name/path:** One fluid column. The name is primary text, followed by an inline abbreviated parent path in tertiary text. Selection reveals the complete path in the inspector or detail panel.
- **Card:** 20 pt padding, 12 pt corner radius, approximately 144 pt tall before gross detail is expanded.
- **Toolbar:** 52 pt unified toolbar; global pill is 34 pt high and at least 230 pt wide.
- **Filter bar:** 38 pt high beneath the toolbar. Hide likely-junk remains visible at the trailing edge.
- **Sidebar:** 220 pt, collapsible, containing volumes and their last-scan state—not a second folder tree.
- **Window minimum:** 1080 × 700 pt. An inspector is optional and closed by default.

### 5. Chrome and materials

Use a standard macOS window with traffic lights and a unified toolbar. Do not custom-draw the title bar.

The list and card sit on opaque surfaces. Only the sidebar may use the system sidebar material; **Reduce Transparency** replaces it with opaque `#191C20`. There are no gradients, floating shadows, glass cards, or background illustrations.

The "what changed" card has three aligned zones:

1. Net Δ and a one-line plain-language summary.
2. Three ranked causes with responsibility percentages.
3. Baseline/current dates, size basis, completeness, exclusions, and Explain.

"What's new" uses the same geometry but contains creation-window results only; it is not a growth card filled with zeros.

### 6. Iconography and accent policy

Use **SF Symbols**, 13 pt Medium, with monochrome secondary coloring. Folder/file symbols appear only where they disambiguate the row; kind remains a text column. No per-extension, per-kind, or per-cause color mapping.

Blue is reserved for:

- The active time-window pill.
- Selection and keyboard focus.
- The primary Scan/Rescan action.
- Text links such as Explain.

Coral and mint appear only on delta glyphs and values. Trash stays neutral until its confirmation dialog; warnings rely on explicit text and symbols, not a red interface.

Full Disk Access guidance uses a native lock symbol and direct copy. `Local only · Open source` appears as a quiet textual link, not a security shield or certification badge.

### 7. Motion

**Principle:** Motion confirms a state transition while preserving spatial and numerical context. Use 120–180 ms ease-out transitions, never count-up numbers, bouncing cards, or animated sorting across a large result set. Reduce Motion removes spatial movement and substitutes an immediate state change or short dissolve.

- **Changing the baseline:** The pill remains fixed while the card values and provenance crossfade over 160 ms. The list updates atomically; rows do not cascade, slide, or animate reordering.
- **Expanding gross detail:** Added/reclaimed detail expands below the net figure over 180 ms while the list's top position remains anchored. With Reduce Motion, the disclosure appears immediately.

### 8. Dark/light stance

Dark is the default and reference appearance. Increase Contrast strengthens text and hairlines without changing semantic hues. A future light appearance requires its own measured token set; it must not be an automatic inversion of this palette.

### 9. Risks and anti-patterns

- **Risk:** Excessive restraint can feel sterile.
  **Mitigation:** Use plain-language headings, comfortable card spacing, and warm primary text rather than adding decorative color.
- **Risk:** Small numeric text can become tiring.
  **Mitigation:** Never reduce data below 12 pt; support larger text by growing rows and allowing horizontal scrolling rather than truncating values.
- **Risk:** Coral/mint can still be skimmed as red/green-only signaling.
  **Mitigation:** The arrow, sign, text label, and VoiceOver description are mandatory in every context.
- **Avoid:** Tiny uppercase metadata, multicolored file icons, neon terminal green, animated treemaps, "safe to delete" color coding, or hiding provenance behind hover-only controls.

---

## Option 2 — Midnight Briefing

**Pitch:** An editorial, card-led workspace that explains the story of the disk in plain language before handing the user a rigorous table.

### 1. Visual character

This direction is warmer and more narrative. A deep midnight-navy background, warm-white text, serif section titles, and larger rows make the application feel approachable without becoming playful.

The opening screen reads like a concise briefing: `What changed`, the net figure, three causes, and why the numbers are trustworthy. The list immediately below remains the largest region and uses the same restrained visual language.

### 2. Type system

| Role | Font and treatment |
|---|---|
| Primary UI | **SF Pro Text**, 13 pt Regular |
| Explanatory copy | **SF Pro Text**, 14 pt Regular with a 20 pt line height |
| Section and card headings | **New York**, 28 pt Semibold |
| Sidebar headings | **SF Pro Text**, 12 pt Medium, sentence case |
| Hero net delta | **SF Mono**, 36 pt Medium |
| Sizes, deltas, rates | **SF Mono**, 13 pt Regular, right-aligned |
| Dates/counts | **SF Pro Text**, 12 pt Regular with monospaced digits |
| Paths | **SF Pro Text**, 12 pt Regular, secondary color |

New York is restricted to major headings such as `What changed` and `What's new`. It never appears in filenames, column headers, numbers, or controls. The editorial layer explains; the data layer remains deliberately mechanical.

### 3. Palette

| Token | Hex | Contrast against base |
|---|---:|---:|
| Window background | `#10131F` | — |
| Elevated surface 1 — briefing card | `#171B2A` | — |
| Elevated surface 2 — menus/badges | `#202639` | — |
| Hairline | `#333B52` | 1.66:1 |
| Primary text | `#F5F1E8` | 16.41:1; target ≥15:1 |
| Secondary text | `#C5C8D4` | 11.09:1; target ≥9:1 |
| Tertiary text | `#969DB2` | 6.84:1; target ≥4.5:1 |
| Interaction accent | `#AFA4FF` | 8.44:1 |

Semantic colors:

- **Growth:** `#FF9D92` salmon with `↑ +…`.
- **Reclaimed:** `#75DAC2` aqua with `↓ −…` and `reclaimed`.
- **Approximate:** `#F2C879` honey with `≈ Approximate`.
- **Stale:** `#A6ACBC` neutral gray with a clock icon and `Stale`.

The card may carry a very restrained semantic tint behind the hero delta only. List rows remain neutral; only the delta glyph and value carry semantic color.

### 4. Density and spacing

- **List rows:** 36 pt, prioritizing comfortable scanning over maximum row count.
- **Card:** 24 pt padding, 16 pt corner radius, approximately 168 pt tall.
- **Card layout:** Left 40% contains net change and provenance; right 60% contains three ranked causes. Gross detail expands beneath both.
- **Toolbar:** 60 pt unified toolbar with a 36 pt global pill pinned in the same position at every window size.
- **Sidebar:** 248 pt with two-line volume entries: volume name, then capacity and last-scan state.
- **List header:** 40 pt with 12 pt Medium labels and generous separation between sortable columns.
- **Filter area:** One horizontal row; active filters appear as textual tokens, while Hide likely-junk stays independently visible.

The list must retain at least 60% of the usable content height at the default window size. Collapsing the briefing card is allowed, but the global pill and provenance summary remain visible.

### 5. Chrome and materials

Use a standard macOS window with a more spacious toolbar and a contents-page-like sidebar. Main content is opaque. The sidebar may use a subtle system material, replaced by `#171B2A` under Reduce Transparency.

Cards use a 1 px border and no drop shadow. Rounded rectangles are limited to the signature card, pills, menus, and badges; the list itself remains squared off and stable.

The Full Disk Access primer reads like a short explanatory page: what DiskDiff can read, why access is needed, what remains local, and where to inspect the source. It uses no heroic illustration or animated permission theater.

### 6. Iconography and accent policy

Use **SF Symbols** with slightly softer 14 pt Regular strokes. Periwinkle identifies selection, focus, links, the global time-window pill, and the primary scan action. It does not color file kinds, attribution categories, or confidence levels.

Cause and confidence treatments are neutral text badges on surface 2:

- `High confidence`
- `Recognizable cause`
- `Review in owning app`

They must not become green/yellow/red safety lights. Deletion guidance remains textual because recognizable does not mean safe.

The only decorative serif and the only large card are the editorial concessions. Everything beneath them behaves like a precise data tool.

### 7. Motion

**Principle:** Motion behaves like turning or expanding a page in a briefing: gentle, brief, and subordinate to reading. Use 180–220 ms transitions, no parallax, no hero-number counting, and no sequential list reveals.

- **Switching between "what's new" and a valid comparison:** The heading and card contents crossfade over 200 ms in the same frame. The pill changes its label without moving, and no growth content appears before a valid baseline exists.
- **Selecting a top cause:** The corresponding list filter appears as a token and the list crossfades over 160 ms. The card does not slide away, and keyboard focus lands on the first result or remains on the invoked control according to the navigation path.

### 8. Dark/light stance

Midnight navy is the primary appearance, including when the rest of macOS is in light mode. A later light version should use warm paper-like surfaces and separately tuned semantic colors; it should not simply invert navy to white. Dark-only v1 is preferable to an unreviewed automatic light theme.

### 9. Risks and anti-patterns

- **Risk:** The briefing can overshadow the workhorse list.
  **Mitigation:** Cap its height, allow collapse, and reserve at least 60% of content height for results.
- **Risk:** Serif headings and rounded cards can drift toward a consumer "cleaner" aesthetic.
  **Mitigation:** No mascots, gradients, gauges, celebratory animations, or reclaimed-space confetti.
- **Risk:** Narrative wording can sound more certain than the scan.
  **Mitigation:** `Approximate`, `Partial`, `Stale`, exclusions, and both scan dates remain attached to the headline.
- **Avoid:** Magazine-style multi-column body copy inside the list, large decorative charts, per-cause accent colors, serif numerals, and marketing language such as `Your Mac needs cleaning!`.

---

## Option 3 — Vector Console

**Pitch:** A keyboard-friendly analyst's console with near-zero decoration, compact rows, and the information density of a professional inspection tool.

### 1. Visual character

This direction makes the list itself the visual identity. It uses crisp rules, compact controls, custom technical typography, and an almost-black blue-gray background. The "what changed" card becomes a shallow diff strip rather than a hero panel.

It remains a native Mac app: standard window controls, SF Symbols, native menus, keyboard focus, and accessibility behavior. It must not imitate a terminal window.

### 2. Type system

Bundle the openly licensed fonts with the application rather than depending on user-installed fonts.

| Role | Font and treatment |
|---|---|
| Primary UI | **Inter**, 13 pt Regular |
| Compact labels | **Inter**, 12 pt Medium |
| Section headings | **Inter**, 20 pt Semibold |
| Hero net delta | **IBM Plex Mono**, 30 pt Medium |
| Sizes, deltas, rates, counts | **IBM Plex Mono**, 12 pt Medium |
| Dates | **IBM Plex Mono**, 11 pt Regular |
| Paths | **Inter**, 12 pt Regular; full copyable path uses IBM Plex Mono in detail |
| Column headings | **Inter**, 11 pt Semibold, sentence case |

All numeric columns are fixed-width and right-aligned. IBM Plex Mono supplies stable digits and clear distinctions between `0/O` and `1/l`; units remain visible rather than being moved into tooltips.

### 3. Palette

| Token | Hex | Contrast against base |
|---|---:|---:|
| Window background | `#0B0E11` | — |
| Elevated surface 1 — diff strip | `#12171C` | — |
| Elevated surface 2 — popovers/detail | `#1A2128` | — |
| Hairline | `#2B3540` | 1.55:1 |
| Primary text | `#EDF3F5` | 17.27:1; target ≥15:1 |
| Secondary text | `#AEBBC2` | 9.85:1; target ≥9:1 |
| Tertiary text | `#84949E` | 6.18:1; target ≥4.5:1 |
| Interaction accent | `#83B6FF` | 9.31:1 |

Semantic colors:

- **Growth:** `#FF9673` orange-coral with `↑ +…`.
- **Reclaimed:** `#6ED6A0` green-mint with `↓ −…` and `reclaimed`.
- **Approximate:** `#E8C56A` yellow with `≈ Approximate`.
- **Stale:** `#9AA6B2` gray with a clock icon and `Stale`.

The console uses semantic color only on glyphs and figures. It never paints rows, file icons, column headers, or treemap tiles with categorical color noise.

### 4. Density and spacing

- **List rows:** 26 pt at the default text size; 30 pt in the optional comfortable-density setting.
- **List grid:** Horizontal separators only, with no zebra stripes.
- **Diff strip:** 12 pt padding, 6 pt corner radius, approximately 96 pt tall.
- **Toolbar:** 44 pt compact unified toolbar; global pill is 28 pt high.
- **Filter/query bar:** 34 pt high, with search, composable filter menus, and an explicit Hide likely-junk checkbox.
- **Sidebar:** None by default. A volume selector lives in the toolbar; an optional 240 pt source pane can be toggled with a standard toolbar control.
- **Detail:** A bottom detail drawer, closed by default, preserves horizontal list space.

At larger accessibility text sizes, row height and control targets expand automatically. Compact density is not allowed to override the user's text-size needs.

### 5. Chrome and materials

Everything is opaque. Reduce Transparency therefore produces no visual change. Surfaces differ by small luminance steps and 1 px rules rather than shadows or blur.

The diff strip shows net Δ, the top three causes, responsibility percentages, and a compact provenance line. Gross added/reclaimed expands into a second row. Without a baseline, the same strip is titled `What's new` and contains only created-window information.

The toolbar keeps Scan, volume selection, the global window pill, and view controls in predictable native positions. Keyboard commands supplement visible controls; they never replace discovery for ordinary users.

### 6. Iconography and accent policy

Use **SF Symbols**, 12 pt Medium, with thin monochrome styling. Blue marks focus, selection, active filters, links, and the global pill. Other buttons remain secondary gray until hovered or focused.

Growth and reclaimed colors appear only beside their corresponding deltas. Approximation never uses the same treatment as a warning about deletion, and cause confidence never receives a traffic-light icon set.

There are no ASCII bars in table cells, decorative hash fragments, fake shell prompts, scanline effects, or animated throughput readouts. Precision comes from stable data and provenance, not terminal aesthetics.

### 7. Motion

**Principle:** Instrumentation should feel immediate. Use 80–120 ms opacity transitions only where they prevent an abrupt contextual jump; selection and navigation are instantaneous. Large list updates never animate, and Reduce Motion eliminates all nonessential dissolves.

- **Applying a filter:** Results replace immediately while the active-filter token fades in over 100 ms. The status line updates the match and top-N counts in the same transaction.
- **Opening scan progress:** A compact progress region appears beneath the toolbar with a 100 ms dissolve. Entries/bytes, current subtree, throughput, unreadable count, Cancel, and Skip update without animated number rolling.

### 8. Dark/light stance

Dark-only for v1 is the strongest expression of this direction. Before investing in a light theme, provide Increase Contrast and comfortable-density variants. Any eventual light console should retain its neutral, rule-based construction rather than becoming a white terminal pastiche.

### 9. Risks and anti-patterns

- **Risk:** Compact type and hidden source navigation can feel hostile to non-experts.
  **Mitigation:** Keep plain-language headings, visible controls, a comfortable-density option, and an obvious volume selector.
- **Risk:** Monospaced precision can imply authority that incomplete data does not deserve.
  **Mitigation:** Approximate/stale/completeness states are as visually prominent as the number itself.
- **Risk:** Custom fonts can make the app feel less native.
  **Mitigation:** Preserve native toolbar, menus, focus rings, controls, SF Symbols, and macOS accessibility conventions.
- **Avoid:** Terminal cosplay, excessive keyboard-only interaction, 10–11 pt body text, cryptic abbreviations, blinking scan indicators, and compressing provenance into icons without labels.

## Comparison

Scores are **1–5**, where 5 is the strongest fit for the stated criterion.

| Criterion | Graphite Instrument | Midnight Briefing | Vector Console |
|---|:---:|:---:|:---:|
| Friendly | 4 | **5** | 3 |
| Modern | **5** | 4 | **5** |
| Sleek | **5** | 4 | **5** |
| Clean | **5** | 4 | **5** |
| Not busy | **5** | 4 | 3 |
| Dark | **5** | **5** | **5** |
| Readable | **5** | **5** | 4 |
| Trust / precision | **5** | **5** | 4 |
| **Total** | **39/40** | **36/40** | **34/40** |

- **Graphite Instrument** is the best balance of warmth, density, native polish, and evidentiary rigor.
- **Midnight Briefing** is the most approachable and best at explanation, but its editorial hierarchy requires discipline to avoid crowding the list.
- **Vector Console** is compelling for expert users, but its density and keyboard-oriented character make the default product less welcoming.

## Recommendation

**Choose Graphite Instrument.** It makes DiskDiff look like a trustworthy native measurement tool rather than either a consumer cleanup product or a terminal wrapped in a window. Its neutral graphite surfaces let the time-window pill and change card carry identity without turning the interface into a dashboard, while 30 pt rows and stable SF Mono figures keep the list efficient and readable. Midnight Briefing's plain-language explanations are worth adopting as copy principles, but Graphite should remain the visual system: fewer typographic voices, less card dominance, stronger day-to-day utility, and the clearest connection between a historical number and its evidence.

## Three highest-leverage decisions regardless of direction

1. **Make provenance part of every metric's visual anatomy.**
   A historical number always travels with its baseline and current dates, size basis, completeness, exclusions, and Explain affordance. The global pill remains fixed; cold start uses a created-time window and shows no growth UI. On-disk is the default size basis, logical size remains inspectable, sparse items expose both, and incomplete/stale comparisons cannot masquerade as authoritative headlines.
2. **Perfect the row before designing any additional visualization.**
   Establish fixed numeric columns, monospaced/tabular figures, right alignment, middle-truncated paths, visible top-N status, atomic list updates, and complete keyboard/VoiceOver labels. Hide likely-junk remains visible with the correct per-view default. This row-and-provenance component becomes the accessible equivalent for every future card or treemap datum.
3. **Ration color, materials, and motion to preserve trust.**
   Keep at least 90% of the interface neutral: one interaction accent, semantic color only on meaningful deltas/states, no per-file kind colors, no row tinting, and no decorative charts. Require glyph plus sign plus text for every delta, respect Reduce Transparency/Reduce Motion/Increase Contrast, and keep these tokens strictly in the SwiftUI presentation layer rather than allowing visual treatment to imply engine-level certainty or deletion safety.
