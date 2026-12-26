# rdp-use Icon Assets

`logo.png` (`1024 × 1024` native-transparent RGBA PNG) is composed deterministically from two preserved sources:

1. **`character.png`**: Unified Fluent 2 sculpted chibi character (`gpt-image-2.5-sunburst`, `1024 × 1024` transparent RGBA).
2. **`badge.svg`**: Pure standalone geometric SVG badge (zero `<image>` tags) with `#logo-artwork` and toggleable `#construction-grid`.

## Geometric Construction Spec

- **Canvas & modular grid:** `viewBox="0 0 1024 1024"`, single base module `M = 16 px` (`64M × 64M`), `3M = 48 px` principal silhouette safe zone (`[48, 976] × [48, 976]`), Teams Squircle crop references (`rx = 224` outer, `rx = 192` inner).
- **Squircle card:** Continuous-curvature superellipse at `x = 62, y = 568`, `392 × 392` (`24.5M × 24.5M`), `p = 88, c1 = 18`, center `C_card = (258, 764)`. 135° `linearGradient` (`gradientUnits="userSpaceOnUse"`, `#FCC83E → #F68B33 → #DF3228`) + clipped upper-left sheen (`0.16 → 0`), no border stroke.
- **RDP `><` mark:** Staggered opposing 90° chevrons without outer circle, calibrated to Microsoft Fluent 2 optical weight (`stroke-width = 42 px`, `60 px` 45° arms, round caps/joins, ink `186 × 230 px`, `23.1 px` inter-chevron clearance, centrosymmetric around `(258, 764)`).

## Rebuilding

```bash
./assets/render.sh
```
