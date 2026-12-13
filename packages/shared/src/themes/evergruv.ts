import type { ThemeDefinition } from "../themePalettes.ts";

// Evergruv 0.6.0 by Georg Lauterbach (https://github.com/georglauterbach/evergruv), MIT; see
// NOTICE. Generated once from its two VS Code theme files with the web theme importer
// (parseVsCodeThemeFile and pairVsCodeThemes), then the main roles were set to the palette
// Noli renders for those files. Syntax colors are the importer's output.
export const EVERGRUV_THEME: ThemeDefinition = {
  id: "evergruv",
  label: "Evergruv",
  appearance: "light",
  colors: {
    canvas: "#f5f5f2",
    chrome: "#f5f5f2",
    toolbar: "#f5f5f2",
    toolbarForeground: "#5c6a72",
    toolbarBorder: "#dcdedd",
    toolbarControl: "#ebebe4",
    toolbarControlForeground: "#5c6a72",
    toolbarControlHover: "#e4e6e4",
    surface: "#fbfbfa",
    surfaceRaised: "#fbfbfa",
    surfaceOverlay: "#fbfbfa",
    text: "#5c6a72",
    textMuted: "#636f76",
    border: "#dcdedd",
    input: "#c3c8c9",
    focus: "#8da101",
    accent: "#8da101",
    accentForeground: "#ebebe4",
    secondary: "#e4e6e4",
    secondaryForeground: "#5c6a72",
    muted: "#ebebe4",
    mutedForeground: "#636f76",
    placeholder: "#788389",
    secondaryLabel: "#636f76",
    iconMuted: "#859095",
    error: "#f85552",
    errorForeground: "#b23c3a",
    errorSurface: "#f5e2df",
    warning: "#d69a00",
    warningForeground: "#8a6400",
    warningSurface: "#f1ead5",
    update: "#8da101",
    updateForeground: "#5d6b00",
    updateSurface: "#e9ebd5",
    accentSurface: "#e4e6e4",
    accentSurfaceForeground: "#5c6a72",
    messageSurface: "#e9eae8",
    messageForeground: "#5c6a72",
    messageAction: "#8da101",
    messageActionForeground: "#ebebe4",
    messageActionHover: "#839618",
    codeBackground: "#ebebe4",
    codeForeground: "#5c6a72",
    searchMatchBackground: "#ecdaa9",
    searchMatchForeground: "#363e42",
    searchMatchActiveBackground: "#d69a00",
    searchMatchActiveForeground: "#1d2021",
    sidebar: "#ebebe4",
    sidebarForeground: "#5c6a72",
    sidebarMutedForeground: "#5f6c73",
    sidebarControlSurface: "#e4e6e4",
    sidebarRowHover: "#e4e6e4",
    sidebarRowActive: "#dadddc",
    sidebarRowSelected: "#dadddc",
    sidebarBorder: "#dcdedd",
    terminalBackground: "#f5f5f2",
    terminalForeground: "#5c6a72",
    terminalCursor: "#8da101",
    terminalSelection: "#dadddc",
    terminalScrollbar: "#c3c8c9",
    terminalScrollbarHover: "#99a2a5",
  },
  variants: {
    dark: {
      canvas: "#1d2021",
      chrome: "#1d2021",
      toolbar: "#1d2021",
      toolbarForeground: "#ddc7a1",
      toolbarBorder: "#343430",
      toolbarControl: "#2a2c2a",
      toolbarControlForeground: "#ddc7a1",
      toolbarControlHover: "#363632",
      surface: "#2a2c2a",
      surfaceRaised: "#30312e",
      surfaceOverlay: "#2a2c2a",
      text: "#ddc7a1",
      textMuted: "#a99a7e",
      border: "#343430",
      input: "#4b4840",
      focus: "#d8a657",
      accent: "#d8a657",
      accentForeground: "#141617",
      secondary: "#2c2d2b",
      secondaryForeground: "#ddc7a1",
      muted: "#2a2c2a",
      mutedForeground: "#a99a7e",
      placeholder: "#90846e",
      secondaryLabel: "#a99a7e",
      iconMuted: "#a99a7e",
      error: "#ea6962",
      errorForeground: "#ea6962",
      errorSurface: "#3a2a2a",
      warning: "#d8a657",
      warningForeground: "#d8a657",
      warningSurface: "#373329",
      update: "#a9b665",
      updateForeground: "#a9b665",
      updateSurface: "#31352b",
      accentSurface: "#363632",
      accentSurfaceForeground: "#ddc7a1",
      messageSurface: "#2a2c2a",
      messageForeground: "#ddc7a1",
      messageAction: "#d8a657",
      messageActionForeground: "#141617",
      messageActionHover: "#d9ad66",
      codeBackground: "#141617",
      codeForeground: "#ddc7a1",
      searchMatchBackground: "#554831",
      searchMatchForeground: "#ddc7a1",
      searchMatchActiveBackground: "#d8a657",
      searchMatchActiveForeground: "#141617",
      sidebar: "#141617",
      sidebarForeground: "#ddc7a1",
      sidebarMutedForeground: "#a99a7e",
      sidebarControlSurface: "#2a2c2a",
      sidebarRowHover: "#2c2d2b",
      sidebarRowActive: "#363632",
      sidebarRowSelected: "#363632",
      sidebarBorder: "#343430",
      terminalBackground: "#1d2021",
      terminalForeground: "#ddc7a1",
      terminalCursor: "#d8a657",
      terminalSelection: "#363632",
      terminalScrollbar: "#4b4840",
      terminalScrollbarHover: "#90846e",
    },
  },
  syntax: {
    light: {
      comment: {
        color: "#959ea2",
      },
      string: {
        color: "#d69a00",
      },
      "string.escape": {
        color: "#5c6a72",
      },
      "string.regex": {
        color: "#d69a00",
      },
      number: {
        color: "#5c6a72",
      },
      boolean: {
        color: "#5c6a72",
      },
      constant: {
        color: "#5c6a72",
      },
      keyword: {
        color: "#f85552",
      },
      "keyword.declaration": {
        color: "#f85552",
      },
      "keyword.import": {
        color: "#f85552",
      },
      operator: {
        color: "#f57d26",
      },
      function: {
        color: "#8da101",
      },
      type: {
        color: "#3a94c5",
      },
      variable: {
        color: "#5c6a72",
      },
      "variable.parameter": {
        color: "#5c6a72",
      },
      "variable.special": {
        color: "#5c6a72",
      },
      property: {
        color: "#5c6a72",
      },
      punctuation: {
        color: "#6f7b82",
      },
      tag: {
        color: "#5c6a72",
      },
      attribute: {
        color: "#5c6a72",
      },
      namespace: {
        color: "#35a77c",
      },
      emphasis: {
        font_style: "italic",
      },
      "emphasis.strong": {
        font_weight: 700,
      },
      foreground: {
        color: "#5c6a72",
      },
    },
    dark: {
      comment: {
        color: "#655f51",
      },
      string: {
        color: "#d8a657",
      },
      "string.escape": {
        color: "#ddc7a1",
      },
      "string.regex": {
        color: "#d8a657",
      },
      number: {
        color: "#ddc7a1",
      },
      boolean: {
        color: "#ddc7a1",
      },
      constant: {
        color: "#ddc7a1",
      },
      keyword: {
        color: "#ea6962",
      },
      "keyword.declaration": {
        color: "#ea6962",
      },
      "keyword.import": {
        color: "#ea6962",
      },
      operator: {
        color: "#e78a4e",
      },
      function: {
        color: "#a9b665",
      },
      type: {
        color: "#7daea3",
      },
      variable: {
        color: "#ddc7a1",
      },
      "variable.parameter": {
        color: "#ddc7a1",
      },
      "variable.special": {
        color: "#ddc7a1",
      },
      property: {
        color: "#ddc7a1",
      },
      punctuation: {
        color: "#c6b391",
      },
      tag: {
        color: "#ddc7a1",
      },
      attribute: {
        color: "#ddc7a1",
      },
      namespace: {
        color: "#89b482",
      },
      emphasis: {
        font_style: "italic",
      },
      "emphasis.strong": {
        font_weight: 700,
      },
      foreground: {
        color: "#ddc7a1",
      },
    },
  },
};
