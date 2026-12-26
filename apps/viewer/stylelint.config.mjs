/** @type {import('stylelint').Config} */
export default {
  extends: ["stylelint-config-standard"],
  plugins: ["stylelint-declaration-strict-value"],
  ignoreFiles: ["dist/**", "src/generated/**"],
  rules: {
    // Allow camelCase class names in CSS Modules (e.g. .stepHeader, .panelBar)
    "selector-class-pattern": null,
    // Allow :global(...) in CSS Modules for Dockview integration if needed
    "selector-pseudo-class-no-unknown": [
      true,
      { ignorePseudoClasses: ["global", "local"] },
    ],
    // Strict Declarative Design System Enforcement:
    // Reject raw colors, raw font sizes, raw radii, raw z-indexes, and raw spacing in component CSS.
    "color-no-hex": true,
    "function-disallowed-list": ["rgb", "rgba", "hsl", "hsla", "oklch", "lab", "lch"],
    "scale-unlimited/declaration-strict-value": [
      [
        "/color$/",
        "fill",
        "stroke",
        "background-color",
        "border-color",
        "outline-color",
        "font-family",
        "font-size",
        "font-weight",
        "border-radius",
        "z-index",
        "gap",
        "row-gap",
        "column-gap",
        "padding",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
        "margin",
        "margin-top",
        "margin-right",
        "margin-bottom",
        "margin-left",
        "box-shadow",
      ],
      {
        ignoreValues: [
          "0",
          "auto",
          "none",
          "inherit",
          "initial",
          "unset",
          "transparent",
          "currentColor",
          "currentcolor",
          "normal",
        ],
        disableFix: true,
      },
    ],
    "declaration-no-important": true,
    "max-nesting-depth": 3,
    "selector-max-id": 0,
    "custom-property-empty-line-before": null,
    "no-descending-specificity": null,
    "media-feature-range-notation": null,
  },
};
