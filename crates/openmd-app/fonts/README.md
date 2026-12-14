# Bundled fonts

`NotoSansCJKsc-subset.otf` — subset of Noto Sans CJK SC Regular (face 2 of
`/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc`, SIL OFL 1.1),
generated with `python3 -m fontTools.subset` (fontTools 4.46.0):

- Coverage (v13): everything the previous subset had (ASCII + Latin-1 +
  Latin Extended-A, general/CJK punctuation, fullwidth forms, Greek, math
  operators, arrows, box drawing, geometric shapes, misc
  symbols/dingbats, hiragana/katakana/bopomofo, the 3500-character
  现代汉语常用字表 and this repo's own CJK characters) **plus every
  GB2312 Hanzi** (6763 characters, so the less-common half of everyday
  written Chinese no longer renders as tofu without a system font)
  **plus 236 personal/place-name characters** outside GB2312 that are
  classic tofu cases (喆堃垚玥珺璟彧翀犇骉麤龘 and the 王字旁 name set).
  8168 codepoints requested and kept, 6945 of them Hanzi, 8146 glyphs.
- Size: 1,665,028 bytes. The pre-v13 subset was 875,952 bytes / 3512
  Hanzi, so the expansion costs +789 KB in the binary (more than paid
  for by the v13 symbol stripping) and roughly doubles Hanzi coverage.
  Covering the whole U+4E00–9FFF block instead was measured and
  rejected: 5,130,428 bytes / 20,976 Hanzi — 3.1x this subset for
  characters almost no document contains; a system CJK font
  remains the full-coverage answer.
- The **bold** subset deliberately stays at the old 3500-Hanzi
  coverage: bold families append this regular subset after the bold
  one, so a rare character in bold text renders at regular weight
  instead of tofu, without paying the expansion twice.

Regeneration: take the previous subset's cmap, union it with every
character encodable in GB2312 (`chr(cp).encode('gb2312')` for
U+3400–9FFF) and the name-character list above, then subset the SC
face with `--unicodes=<that list> --no-hinting
--layout-features='kern' --name-IDs='*' --notdef-outline
--recalc-bounds`.

The font is embedded into the binary with `include_bytes!` and used only
when no system CJK font is found, so Chinese still renders in exported
PDFs on machines without CJK fonts installed.

## Embedded serif fallback

`DejaVuSerif-subset.ttf` — subset of DejaVu Serif (Regular) from
`/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf`. DejaVu fonts are
freely redistributable (permissive DejaVu license, based on the
Bitstream Vera license; see https://dejavu-fonts.github.io/License.html).
Generated with `python3 -m fontTools.subset` (fontTools 4.46.0):

- Coverage: Basic Latin (U+0020–007E), Latin-1 (U+00A0–00FF),
  Latin Extended-A (U+0100–017F), Greek and Greek Extended
  (U+0370–03FF, U+1F00–1FFE subset ranges), general punctuation
  (U+2010–2027, U+2030–205E), euro sign, arrows U+2190–2193,
  math operators U+2200–22FF, fi/fl ligatures — 834 codepoints,
  903 glyphs. No CJK (the CJK fallback covers Chinese).
- Size: 59,976 bytes (< 120 KB target). Bold is not embedded: the
  serif loader has always registered a single face.

```
python3 -m fontTools.subset /usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf \
  --output-file=DejaVuSerif-subset.ttf \
  --unicodes='U+0020-007E,U+00A0-00FF,U+0100-017F,U+0370-03FF,U+1F00-1F15,U+1F18-1F1D,U+1F20-1F45,U+1F48-1F4D,U+1F50-1F57,U+1F59,U+1F5B,U+1F5D,U+1F5F-1F7D,U+1F80-1FB4,U+1FB6-1FC4,U+1FC6-1FD3,U+1FD6-1FDB,U+1FDD-1FEF,U+1FF2-1FF4,U+1FF6-1FFE,U+2010-2027,U+2030-205E,U+20AC,U+2190-2193,U+2200-22FF,U+FB01-FB02' \
  --no-hinting --layout-features='kern,liga' --name-IDs='1,2,4,6' \
  --notdef-outline --recalc-bounds
```

The font is embedded with `include_bytes!` and registered as the
`serif` family only when no system serif face is found (system
serif first, embedded subset second, CJK fallback last), so serif
mode still renders serif on machines without a serif font.

## Embedded bold subsets (v12)

`NotoSansCJKsc-Bold-subset.otf` — subset of Noto Sans CJK SC Bold
(face 2 of `/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc`,
SIL OFL 1.1), same character list and flags as the regular subset
above; 873,112 bytes. `DejaVuSerif-Bold-subset.ttf` — subset of
DejaVu Serif Bold with the same unicodes/flags as the regular
serif subset; 56,248 bytes.

Both are registered as the last-resort faces of the `bold` /
`serif-bold` / `mono-bold` font families (system bold faces are
scanned first), so `**bold**` and headings render with true bold
glyphs — CJK included — even on machines with no bold font
installed. Regeneration mirrors the regular subsets, swapping the
source face to the Bold one.
