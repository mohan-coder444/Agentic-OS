# Nexus AI — Design System

A quiet, editorial interface built to make a nine-agent workspace feel like one
voice. Dark is the default; light is a first-class peer, not an afterthought.

Everything visual resolves through CSS variables in `src/index.css`, so a theme
change never needs a component change.

---

## 1. Principles

1. **One accent, used sparingly.** Brass marks the primary action, the active
   state, and the brand. Red and amber carry meaning only (destructive, warning)
   and never appear as decoration.
2. **Serif voice, sans body.** Display type is Instrument Serif — headlines,
   empty states, modal titles. Everything you scan or operate is Geist. Numbers
   are Geist Mono with tabular figures.
3. **Structure over ornament.** Hierarchy comes from scale, spacing, and hairline
   borders. No gradients on text, no glassmorphism cards, no drop shadows on
   flat surfaces. Depth is reserved for things that actually float (modals,
   menus, the mobile drawer).
4. **Quiet until needed.** Controls sit at muted contrast and rise to full ink on
   hover. Nothing blinks, bounces, or auto-plays.
5. **Same bones in both themes.** Light mode changes luminance, not layout. A
   component that only looks right in one theme is a bug.

---

## 2. Color

### Dark — "Obsidian & Brass"

| Token | Value | Use |
| --- | --- | --- |
| `--bg` | `#0A0B0D` | app background |
| `--bg-elev` | `#101216` | header, sidebar, modals |
| `--surface` | `#14171C` | cards, inputs, list rows |
| `--surface-2` | `#1A1E24` | hover, inset toolbars, chips |
| `--surface-3` | `#22272F` | pressed / deepest inset |
| `--border` | `rgba(237,234,228,.08)` | hairlines |
| `--border-strong` | `rgba(237,234,228,.15)` | hover borders, dividers |
| `--text` | `#EDEAE4` | body and headings |
| `--text-muted` | `#9C9A93` | secondary copy |
| `--text-subtle` | `#7A7C82` | labels, meta, placeholders |
| `--accent` | `#D9A441` | brass: primary action, active state |
| `--accent-hover` | `#E7B75C` | brass hover |
| `--accent-ink` | `#1A1206` | text on brass |
| `--accent-soft` | `rgba(217,164,65,.10)` | selection, active row |
| `--accent-line` | `rgba(217,164,65,.30)` | accent borders |

### Light — "Porcelain & Brass"

| Token | Value | Use |
| --- | --- | --- |
| `--bg` | `#F7F4ED` | app background (warm paper) |
| `--bg-elev` | `#FBF9F4` | header, sidebar, modals |
| `--surface` | `#FFFFFF` | cards, inputs |
| `--surface-2` | `#F1EDE4` | hover, toolbars |
| `--surface-3` | `#E9E3D6` | pressed / inset |
| `--border` | `rgba(26,24,20,.10)` | hairlines |
| `--border-strong` | `rgba(26,24,20,.19)` | hover borders |
| `--text` | `#191713` | body and headings |
| `--text-muted` | `#5C574E` | secondary copy |
| `--text-subtle` | `#6F695E` | labels, meta |
| `--accent` | `#9A6B12` | bronze — brass darkened for AA on paper |
| `--accent-hover` | `#7E560C` | bronze hover |
| `--accent-ink` | `#FFF9EC` | text on bronze |
| `--accent-soft` | `rgba(154,107,18,.08)` | selection, active row |
| `--accent-line` | `rgba(154,107,18,.26)` | accent borders |

### Status

`--success` / `--warning` / `--danger`, each with a `-soft` fill and a `-line`
border, tuned per theme. Use the triplet, never a raw hex:

```jsx
<span className="border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] text-danger">
```

Or just use `<Badge tone="ok | warn | danger">`, which applies the triplet.

### Rules

- **Never** use a Tailwind opacity modifier on a CSS-variable color
  (`bg-surface/40` works only where the palette is a literal). Use
  `surface2` / `surface3` / `*-soft` instead.
- Hard-coded colors are limited to: the Monaco theme (dark in both themes, see
  §7) and the preview iframe's white canvas.
- Text on brass is always `text-brass-ink`, never white.

---

## 3. Type

| Role | Family | Class | Notes |
| --- | --- | --- | --- |
| Display | Instrument Serif | `font-display` | 400 only, tight tracking (`-0.018em` to `-0.022em`), `leading-[0.97]`–`1.02` |
| UI | Geist Variable | default (`font-sans`) | 13–14.5px body, 12–13px controls |
| Numerals / code | Geist Mono Variable | `.mono` / `font-mono` | tabular figures; used for IDs, sizes, timings, flags |
| Label | Geist | `.micro` | 11px, `0.12em` caps, `--text-subtle` |

Scale in practice: `11` micro · `12` meta · `12.5` dense rows · `13` controls and
body · `14.5` message body · `clamp(2.2rem, 4.6vw, 3.1rem)` section hero ·
`clamp(2.5rem, 6.4vw, 4.25rem)` login hero.

Brand lockup: `Cortex` in serif + `AI` in serif italic brass, followed by a
`NEXUS PLATFORM` micro-label separated by a hairline rule (`src/brand.jsx`).

---

## 4. Space, radius, elevation

- **Grid**: 4px base. Component padding `12/16`, section gaps `24/32`, page
  gutters `20` mobile / `32` desktop.
- **Radius**: `rounded-lg` (8) inputs and buttons, `rounded-xl` (12) cards,
  `rounded-2xl` (16) modals and panels, `rounded-full` for dots and avatars.
- **Borders**: 1px hairline always. Hover promotes `border-line` →
  `border-line-strong`; there is no 2px border anywhere.
- **Shadow**: only two — `shadow-card` (resting card, barely there) and
  `shadow-float` (modal, menu, drawer). Everything else is flat.
- **Grain**: one fixed `.grain` layer at 2.8% (dark) / 3.6% (light), plus a
  single `.ambient` brass glow at the top of the app. Both are `pointer-events:
  none` and never attach to scrolling content.

---

## 5. Components

Source of truth: `src/ui/primitives.jsx`, `Modal.jsx`, `toast.jsx`,
`confirm.jsx`, `theme.jsx`.

**Button** — `primary` (brass fill, `text-brass-ink`, inset highlight),
`secondary` (surface fill + hairline), `ghost` (text only), `danger`
(`--danger-soft` fill + `--danger-line` border). Sizes `xs/sm/md`. Every button
has a visible hover shift and `active:translate-y-px`; disabled drops to 50%
opacity and loses the cursor.

**IconButton** — square, hairline border, `aria-label` required. Toolbar icon
buttons are `sm` (26px).

**Segmented** — the only tab control. Active segment is brass fill on the
primary nav, and `bg-surface` + `text-ink` inside cards. Always wrapped in a
`role="tablist"` with `aria-selected`.

**Input / Select** — `h-9`, surface fill, brass focus ring (`3px` soft). `Input`
defaults to `w-full`; pass any `w-*`, `flex-*`, or `basis-*` class to opt out —
this is deliberate, because Tailwind resolves conflicting width utilities by
stylesheet order, not class order.

**Badge** — 10px caps, `ok | warn | danger | brass | neutral`. Status text
always sits next to a dot (`Dot`) in list rows.

**Modal** — one shell for every dialog: header with icon chip + title +
description, scrolling body, right-aligned footer. `iconTone="danger"` switches
the chip to the red triplet so a destructive confirm reads as one.

**Toast** — bottom-right, 4s, `success | error | info`, dismissible. Replaces
every `window.alert`.

**Confirm** — `useConfirm()` returns a promise; renders through `Modal` with
`danger` tone when deletion is involved. Replaces every `window.confirm`.

**EmptyState** — icon chip, serif headline, one sentence, one action. Used for
"nothing open yet", "no builds", "no downloads".

**Skeleton** — surface2 blocks with a slow shimmer; used for boot and list
loading. Never a spinner on a full page.

---

## 6. Motion

- Durations: `150ms` hover/color, `180–220ms` overlays, `420ms` entrance.
- Easing: `cubic-bezier(.22,.61,.36,1)` (`ease-out`, also `transitionTimingFunction.out`).
- Entrance: `animate-rise` / `.rise` — 7px up + fade. One per surface, never
  staggered across a list.
- Hover is color and border only. No scale on cards, no shadow bloom.
- `prefers-reduced-motion: reduce` disables entrance animations, the typing
  caret, and scroll smoothing (covered in `index.css`).

---

## 7. Code surfaces

`src/ui/monaco.js` defines `cortex-dark`, a single hand-tuned theme used in
**both** app themes — code is documentation, and switching its palette on theme
change hurts readability. Options: no minimap, no validation decorations, no
overview-ruler lanes, `wordWrap: on`, mono 12/1.75, transparent background so
the panel token paints it.

Inline `CodePreview` renders an iframe **only** for HTML fenced blocks (or a CSS
block that looks like a layout). A ````conf` or ````python` block is prose and
renders as code — not as a blank white card.

Every preview iframe (Build view and chat artifact panel) shows a shimmering
**Loading preview** plate until its `load` event fires. Generated pages pull
webfonts and images, so the document paints seconds after the iframe mounts —
without the plate the device frame shows a white void in the meantime. A
generated `index.html` is usually a complete document: use it as-is and splice
in `style.css` / `script.js` rather than nesting a second `<html><body>`
around it.

Monaco is self-hosted from `monaco-editor` and loaded with `React.lazy` through
`src/ui/CodeEditor.jsx`. The core editor, HTML/CSS/JavaScript grammars, and an
editor worker form a deferred chunk, so the initial chat bundle stays lean and
the **Code** tab works without external network access. The editor remains
read-only, with validation disabled.

---

## 8. Accessibility

- Focus is always visible: `2px` brass outline, `2px` offset, `6px` radius.
- Contrast targets AA: light-theme brass is darkened specifically to keep
  accent-on-paper legible; `--text-subtle` is the lightest text allowed on `--bg`.
- Every icon-only control carries `aria-label` (+ `title` where the tooltip text
  differs from the action).
- Dialogs are `role="dialog"` + `aria-modal`, close on `Escape` and scrim click;
  confirms accept `Enter`.
- Status is never color-only — always a label next to the dot.
- Mobile drawer traps the page with a scrim and closes on tap; the hamburger
  toggles and its label flips between "Open sidebar" and "Close sidebar".

---

## 9. File map

```
src/index.css            tokens, base layer, .prose-cortex, grain/ambient
tailwind.config.js       semantic color + font + shadow aliases
src/brand.jsx            Wordmark, Mark, Avatar
src/ui/theme.jsx         ThemeProvider (localStorage `cortex-theme`)
src/ui/ThemeToggle.jsx   sun/moon toggle
src/ui/primitives.jsx    Button, IconButton, Segmented, Pill, Input, Select,
                         Badge, Dot, Skeleton, EmptyState
src/ui/Modal.jsx         dialog shell (+ iconTone)
src/ui/toast.jsx         ToastProvider / useToast
src/ui/confirm.jsx       ConfirmProvider / useConfirm
src/ui/monaco.js         cortex-dark theme + shared editor options
design/mockup.html       the approved static contract (?theme=dark|light)
```

Adding a surface: compose primitives, use only semantic classes
(`bg-elev`, `text-muted`, `border-line`, `brass`), and check it in both themes at
1440×900 and 390×844 before calling it done.
