import type { ThemeDefinition } from "../themePalettes.ts";

// Generated with the VS Code theme importer from arcticicestudio.nord-visual-studio-code 0.19.0 on Open VSX
// (nord-light-color-theme.json and nord-color-theme.json; MIT, see NOTICE). Accents, borders and the
// code background are set from the theme's own palette.
// The light colors are IllegalStudio.nord-light-theme 1.0.1 (MIT).
export const NORD_THEME: ThemeDefinition = {
  id: "nord",
  label: "Nord",
  appearance: "light",
  colors: {
    canvas: "#eceff4",
    chrome: "#eceff4",
    toolbar: "#eceff4",
    toolbarForeground: "#151618",
    toolbarBorder: "#cbced4",
    toolbarControl: "#dadfe5",
    toolbarControlForeground: "#151618",
    toolbarControlHover: "#ccd2da",
    surface: "#e5e9f0",
    surfaceRaised: "#e5e9f0",
    surfaceOverlay: "#eceff4",
    text: "#2e3440",
    textMuted: "#4c566a",
    border: "#d8dee9",
    input: "#d8dee9",
    focus: "#5e81ac",
    accent: "#5e81ac",
    accentForeground: "#000000",
    secondary: "#d7dbe2",
    secondaryForeground: "#151618",
    muted: "#dfe2e6",
    mutedForeground: "#626366",
    placeholder: "#5f6265",
    secondaryLabel: "#686a6d",
    iconMuted: "#686a6d",
    error: "#ae4750",
    errorForeground: "#c10007",
    errorSurface: "#eddfe5",
    warning: "#7f6614",
    warningForeground: "#af4800",
    warningSurface: "#ede8e0",
    update: "#5e81ac",
    updateForeground: "#151618",
    updateSurface: "#cdd2d9",
    accentSurface: "#d8dee9",
    accentSurfaceForeground: "#151618",
    messageSurface: "#c9cfd6",
    messageForeground: "#151618",
    messageAction: "#4c6f9a",
    messageActionForeground: "#ffffff",
    messageActionHover: "#5e81ac",
    codeBackground: "#e5e9f0",
    codeForeground: "#151618",
    searchMatchBackground: "#c3bba0",
    searchMatchForeground: "#2e3440",
    searchMatchActiveBackground: "#ebcb8b",
    searchMatchActiveForeground: "#2e3440",
    sidebar: "#e5e9f0",
    sidebarForeground: "#2e3440",
    sidebarMutedForeground: "#5e6165",
    sidebarControlSurface: "#d3d8e0",
    sidebarRowHover: "#e5e9f0",
    sidebarRowActive: "#e5e9f0",
    sidebarRowSelected: "#d8dee9",
    sidebarBorder: "#d8dee9",
    terminalBackground: "#eceff4",
    terminalForeground: "#2e3440",
    terminalCursor: "#2e3440",
    terminalSelection: "#d8dee9",
    terminalScrollbar: "#c8d0da",
    terminalScrollbarHover: "#a5a8ad",
  },
  variants: {
    dark: {
      canvas: "#2e3440",
      chrome: "#2e3440",
      toolbar: "#2e3440",
      toolbarForeground: "#eaeff3",
      toolbarBorder: "#545a5f",
      toolbarControl: "#474c51",
      toolbarControlForeground: "#eaeff3",
      toolbarControlHover: "#535a60",
      surface: "#2e3440",
      surfaceRaised: "#2e3440",
      surfaceOverlay: "#3b4252",
      text: "#d8dee9",
      textMuted: "#c7cdd8",
      border: "#3b4252",
      input: "#3b4252",
      focus: "#88c0d0",
      accent: "#88c0d0",
      accentForeground: "#2e3440",
      secondary: "#484f56",
      secondaryForeground: "#eaeff3",
      muted: "#3f4449",
      mutedForeground: "#adb2b6",
      placeholder: "#a9aeb2",
      secondaryLabel: "#a0a6ad",
      iconMuted: "#a0a6ad",
      error: "#e17f87",
      errorForeground: "#ff8583",
      errorSurface: "#4f3642",
      warning: "#ebcb8b",
      warningForeground: "#ffb900",
      warningSurface: "#4f4436",
      update: "#88c0d0",
      updateForeground: "#eaeff3",
      updateSurface: "#525b62",
      accentSurface: "#434c5e",
      accentSurfaceForeground: "#eaeff3",
      messageSurface: "#566068",
      messageForeground: "#eaeff3",
      messageAction: "#88c0d0",
      messageActionForeground: "#2e3440",
      messageActionHover: "#99cad8",
      codeBackground: "#292e39",
      codeForeground: "#eaeff3",
      searchMatchBackground: "#40505d",
      searchMatchForeground: "#d8dee9",
      searchMatchActiveBackground: "#526c7a",
      searchMatchActiveForeground: "#ffffff",
      sidebar: "#2e3440",
      sidebarForeground: "#d8dee9",
      sidebarMutedForeground: "#b0b5ba",
      sidebarControlSurface: "#494f54",
      sidebarRowHover: "#3b4252",
      sidebarRowActive: "#434c5e",
      sidebarRowSelected: "#434c5e",
      sidebarBorder: "#3b4252",
      terminalBackground: "#2e3440",
      terminalForeground: "#d8dee9",
      terminalCursor: "#d8dee9",
      terminalSelection: "#3f4758",
      terminalScrollbar: "#3b4252",
      terminalScrollbarHover: "#83888c",
    },
  },
  syntax: {
    light: {
      comment: {
        color: "#5f6a7e",
        font_style: "italic",
      },
      string: {
        color: "#577140",
      },
      "string.escape": {
        color: "#1c7473",
        font_weight: 700,
      },
      "string.regex": {
        color: "#7f6614",
        font_weight: 700,
      },
      number: {
        color: "#865b7f",
        font_weight: 700,
      },
      boolean: {
        color: "#865b7f",
        font_weight: 700,
      },
      constant: {
        color: "#7f6614",
        font_weight: 700,
      },
      keyword: {
        color: "#3b5e85",
        font_weight: 700,
      },
      "keyword.declaration": {
        color: "#3b5e85",
        font_weight: 700,
      },
      "keyword.import": {
        color: "#3b5e85",
        font_weight: 700,
      },
      operator: {
        color: "#4b6c8c",
        font_style: "normal",
        font_weight: 400,
      },
      function: {
        color: "#0c7482",
      },
      type: {
        color: "#1c7473",
      },
      variable: {
        color: "#2e3440",
      },
      "variable.parameter": {
        color: "#2e3440",
        font_style: "italic",
      },
      "variable.special": {
        color: "#2e3440",
      },
      property: {
        color: "#975943",
      },
      punctuation: {
        color: "#4c566a",
      },
      tag: {
        color: "#4b6c8c",
      },
      attribute: {
        color: "#1c7473",
      },
      title: {
        color: "#3b5e85",
        font_weight: 700,
      },
      emphasis: {
        color: "#2e3440",
        font_style: "italic",
      },
      "emphasis.strong": {
        color: "#2e3440",
        font_weight: 700,
      },
      "diff.plus": {
        color: "#577140",
      },
      "diff.minus": {
        color: "#ae4750",
      },
      foreground: {
        color: "#2e3440",
      },
    },
    dark: {
      comment: {
        color: "#616e88",
      },
      string: {
        color: "#a3be8c",
      },
      "string.escape": {
        color: "#ebcb8b",
      },
      "string.regex": {
        color: "#ebcb8b",
      },
      number: {
        color: "#b48ead",
      },
      boolean: {
        color: "#81a1c1",
      },
      constant: {
        color: "#d8dee9",
      },
      keyword: {
        color: "#81a1c1",
      },
      "keyword.declaration": {
        color: "#81a1c1",
      },
      "keyword.import": {
        color: "#81a1c1",
      },
      operator: {
        color: "#81a1c1",
      },
      function: {
        color: "#88c0d0",
      },
      type: {
        color: "#8fbcbb",
      },
      variable: {
        color: "#d8dee9",
      },
      "variable.parameter": {
        color: "#d8dee9",
      },
      "variable.special": {
        color: "#81a1c1",
      },
      property: {
        color: "#d8dee9",
      },
      punctuation: {
        color: "#eceff4",
      },
      tag: {
        color: "#81a1c1",
      },
      attribute: {
        color: "#8fbcbb",
      },
      title: {
        color: "#88c0d0",
      },
      "emphasis.strong": {
        font_weight: 700,
      },
      "diff.plus": {
        color: "#a3be8c",
      },
      "diff.minus": {
        color: "#bf616a",
      },
      foreground: {
        color: "#d8dee9",
      },
    },
  },
  signal: {
    light: {
      ok: "#577140",
      info: "#0c7482",
    },
    dark: {
      ok: "#a3be8c",
      info: "#88c0d0",
    },
  },
};
