// Evergruv 0.6.0 by Georg Lauterbach (georglauterbach/evergruv,
// https://github.com/georglauterbach/evergruv), MIT: see LICENSE in this
// directory. The extension's manifest and theme files, verbatim, keyed by
// their path in the extension. They are JSONC, so they ship as text that
// evergruvTheme() parses like an Open VSX install; a TypeScript module is
// the one form every bundler (Vite, Metro) loads without configuration.
// The texts contain no backslashes, backticks or "${", so each template
// literal is the file byte for byte.

export const EVERGRUV_SOURCES: Readonly<Record<string, string>> = {
  "package.json": `{
  "name": "evergruv",
  "displayName": "Evergruv",
  "version": "0.6.0",
  "description": "A color theme based on @sainnhe's excellent Everforest Light & Gruvbox Material Dark",
  "author": "georglauterbach (https://github.com/georglauterbach)",
  "publisher": "georglauterbach",
  "sponsor": {
    "url": "https://github.com/sponsors/georglauterbach"
  },
  "pricing": "Free",
  "homepage": "https://github.com/georglauterbach/evergruv",
  "repository": {
    "type": "git",
    "url": "https://github.com/georglauterbach/evergruv.git"
  },
  "bugs": {
    "url": "https://github.com/georglauterbach/evergruv/issues"
  },
  "license": "MIT",
  "icon": "assets/icon.png",
  "files": [
    "assets/icon.png",
    "themes",
    "LICENSE"
  ],
  "contributes": {
    "themes": [
      {
        "label": "Evergruv (Everforest) Light",
        "uiTheme": "vs",
        "path": "./themes/vs_code.light.json"
      },
      {
        "label": "Evergruv (Gruvbox Material) Dark",
        "uiTheme": "vs-dark",
        "path": "./themes/vs_code.dark.json"
      }
    ]
  },
  "keywords": [
    "gruvbox material dark",
    "everforest light",
    "theme"
  ],
  "galleryBanner": {
    "color": "#1D2021",
    "theme": "dark"
  },
  "engines": {
    "vscode": "^1.100.0"
  },
  "categories": [
    "Themes"
  ],
  "extensionKind": [
    "ui",
    "workspace"
  ],
  "capabilities": {
    "untrustedWorkspaces": {
      "supported": true
    },
    "virtualWorkspaces": true
  }
}
`,
  "themes/vs_code.dark.json": `// VS Code color scheme definition for the theme Evergruv
//
// REF https://github.com/georglauterbach/evergruv
//     https://code.visualstudio.com/api/references/theme-color
{
  "$schema": "vscode://schemas/color-theme",
  "type": "dark",
  // ! SEMANTIC HIGHLIGHTING
  "semanticHighlighting": true,
  "semanticTokenColors": {
    // * -- standard token types
    // REF https://code.visualstudio.com/api/language-extensions/semantic-highlight-guide#standard-token-types-and-modifiers
    "namespace": "#89B482",
    "class": "#7DAEA3",
    "enum": "#7DAEA3",
    "interface": {
      "foreground": "#7DAEA3",
      "italic": true
    },
    "struct": "#7DAEA3",
    "typeParameter": "#E78A4E",
    "type": "#7DAEA3",
    "parameter": "#DDC7A1",
    "variable": "#DDC7A1",
    "property": "#DDC7A1",
    "enumMember": "#DDC7A1",
    "decorator": "#A9B665",
    "event": "#89B482",
    "function": "#A9B665",
    "function.async": {
      "italic": true
    },
    "method": "#A9B665",
    "method.async": {
      "italic": true
    },
    "macro": "#D3869B",
    "label": "#D3869B",
    "comment": "#DDC7A160", // ~~~
    "string": "#D8A657",
    "keyword": "#EA6962",
    "number": "#DDC7A1",
    "regexp": "#E78A4E",
    "operator": "#E78A4E",
    // * -- custom token types
    "boolean": "#DDC7A1",
    "builtinAttribute": "#EA6962",
    "builtinType": "#7DAEA3",
    "const": "#DDC7A1",
    "*.deprecated": {
      "strikethrough": true
    },
    "comment.documentation": {
      "foreground": "#DDC7A180", // ~~~
    },
    "*.documentation": {
      "bold": true,
      "italic": false
    },
    "formatSpecifier": "#E78A4E",
    "key": "#D3869B",
    "static": "#DDC7A1",
    "table": "#89B482",
    "typeAlias": "#7DAEA3",
    // * -- language-specific token types
    // Rust
    "derive:rust": "#D3869B",
    "deriveHelper:rust": "#DDC7A1",
    "generic:rust": "#DDC7A1",
    "lifetime:rust": "#E78A4E",
  },
  // ! WORKBENCH
  "colors": {
    "foreground": "#DDC7A1E0",
    "descriptionForeground": "#DDC7A1E0",
    "focusBorder": "#D8A657",
    // ! Activity Bar
    //   -- note: contains symbols for file explorer, search, etc.
    "activityBar.background": "#1D2021",
    "activityBar.foreground": "#DDC7A1",
    "activityBar.activeBackground": "#00000000",
    "activityBar.activeFocusBorder": "#00000000",
    "activityBar.activeBorder": "#00000000",
    "activityBar.inactiveForeground": "#DDC7A160",
    "activityBarBadge.background": "#D8A657",
    "activityBarBadge.foreground": "#141617",
    // ! Badges
    "badge.background": "#D8A657",
    "badge.foreground": "#141617",
    // ! Buttons
    "button.background": "#D8A657E0",
    "button.foreground": "#141617",
    "button.border": "#D8A65780",
    "button.hoverBackground": "#D8A657",
    "button.secondaryBackground": "#141617",
    "button.secondaryForeground": "#DDC7A1",
    "button.secondaryBorder": "#D8A65780",
    "button.secondaryHoverBackground": "#1D2021",
    "button.separator": "#00000000",
    // ! Charts
    "charts.foreground": "#DDC7A1",
    "charts.blue": "#7DAEA3",
    "charts.green": "#A9B665",
    "charts.orange": "#E78A4E",
    "charts.purple": "#D3869B",
    "charts.red": "#EA6962",
    "charts.yellow": "#D8A657",
    // ! Checkboxes
    "checkbox.background": "#141617",
    "checkbox.border": "#DDC7A180",
    "checkbox.foreground": "#D8A657",
    // ! Debugging
    // * -- editor
    "editor.stackFrameHighlightBackground": "#D8A65710",
    // * -- bar icons
    "debugIcon.startForeground": "#A9B665",
    "debugIcon.continueForeground": "#7DAEA3",
    "debugIcon.pauseForeground": "#7DAEA3",
    "debugIcon.stepIntoForeground": "#7DAEA3",
    "debugIcon.stepOutForeground": "#7DAEA3",
    "debugIcon.stepBackForeground": "#7DAEA3",
    "debugIcon.stepOverForeground": "#7DAEA3",
    "debugIcon.restartForeground": "#89B482",
    "debugIcon.stopForeground": "#EA6962",
    "debugIcon.disconnectForeground": "#D3869B",
    // * -- breakpoints
    "debugIcon.breakpointUnverifiedForeground": "#EA6962",
    "debugIcon.breakpointDisabledForeground": "#DDC7A1",
    "debugIcon.breakpointForeground": "#D8A657",
    // * -- console
    "debugConsole.infoForeground": "#7DAEA3",
    "debugConsole.warningForeground": "#D8A657",
    "debugConsole.errorForeground": "#EA6962",
    "debugConsole.sourceForeground": "#DDC7A1",
    // * -- tokens
    "debugTokenExpression.boolean": "#DDC7A1",
    "debugTokenExpression.error": "#EA6962",
    "debugTokenExpression.name": "#DDC7A1",
    "debugTokenExpression.number": "#D3869B",
    "debugTokenExpression.string": "#A9B665",
    "debugTokenExpression.value": "#DDC7A1",
    "debugTokenExpression.type": "#89B482",
    // ! Dropdown Menus
    "dropdown.background": "#141617",
    "dropdown.border": "#D8A65780",
    "dropdown.foreground": "#DDC7A1",
    // ! Editor
    // * -- core
    "editor.background": "#1D2021",
    "editor.foreground": "#DDC7A1", // applies to all editor windows
    "editorCursor.foreground": "#7DAEA3", // cursor color
    "editorWhitespace.foreground": "#DDC7A120", // whitespace indicator color
    "editorLightBulb.foreground": "#D8A657", // light bulb color
    "editorLink.activeForeground": "#D8A657", // CTRL+mouse -> go to definition / declaration
    // * -- sticky scroll
    "editorStickyScroll.shadow": "#14161780", // ~~~
    // * -- active lines & line numbers
    "editor.lineHighlightBackground": "#DDC7A10A",
    "editor.inactiveLineHighlightBackground": "#DDC7A108",
    "editorLineNumber.activeForeground": "#DDC7A1C0",
    "editorLineNumber.foreground": "#DDC7A140", // ~~~
    // * -- highlights
    // * -- -- same Word
    "editor.wordHighlightBackground": "#DDC7A10C",
    "editor.wordHighlightStrongBackground": "#DDC7A120",
    // * -- -- selections
    "editor.selectionBackground": "#DDC7A120",
    "editor.selectionHighlightBackground": "#DDC7A10C",
    "editor.inactiveSelectionBackground": "#DDC7A10A",
    // * -- -- hover
    "editor.hoverHighlightBackground": "#DDC7A120",
    // * -- -- search (& replace)
    "editor.findMatchBackground": "#DDC7A160", // ~~~
    "editor.findMatchHighlightBackground": "#DDC7A120", // ~~~
    "editor.rangeHighlightBackground": "#D8A65710",
    "editor.findRangeHighlightBackground": "#D8A65710",
    // * -- -- brackets
    "editorBracketHighlight.foreground1": "#D8A657",
    "editorBracketHighlight.foreground2": "#A9B665",
    "editorBracketHighlight.foreground3": "#89B482",
    "editorBracketHighlight.foreground4": "#7DAEA3",
    "editorBracketHighlight.foreground5": "#D3869B",
    "editorBracketHighlight.foreground6": "#7DAEA3",
    "editorBracketMatch.background": "#DDC7A160",
    "editorBracketMatch.border": "#00000000",
    "editorBracketPairGuide.activeBackground1": "#D8A657",
    "editorBracketPairGuide.activeBackground2": "#A9B665",
    "editorBracketPairGuide.activeBackground3": "#89B482",
    "editorBracketPairGuide.activeBackground4": "#7DAEA3",
    "editorBracketPairGuide.activeBackground5": "#D3869B",
    "editorBracketPairGuide.activeBackground6": "#7DAEA3",
    "editorBracketHighlight.unexpectedBracket.foreground": "#EA6962",
    // * -- breadcrumbs
    "breadcrumb.background": "#1D2021",
    "breadcrumb.foreground": "#DDC7A1C0",
    "breadcrumb.focusForeground": "#DDC7A1E0",
    "breadcrumb.activeSelectionForeground": "#DDC7A1",
    "breadcrumbPicker.background": "#141617",
    // * -- hints, ..., warnings, error
    "editorHint.foreground": "#A9B665",
    "editorInfo.background": "#00000000",
    "editorInfo.foreground": "#7DAEA3",
    "editorWarning.background": "#00000000",
    "editorWarning.foreground": "#D8A657",
    "editorError.background": "#00000000",
    "editorError.foreground": "#EA6962",
    // * -- groups (of tabs)
    "editorGroupHeader.tabsBackground": "#141617",
    "editorGroupHeader.noTabsBackground": "#141617",
    "editorGroupHeader.border": "#1D2021",
    "editorGroupHeader.tabsBorder": "#1D2021",
    "editorGroup.border": "#DDC7A10C",
    "editorGroup.focusedEmptyBorder": "#DDC7A10C",
    "editorGroup.dropBackground": "#D8A65710",
    // * -- tabs
    "tab.border": "#00000000",
    "tab.activeBackground": "#1D2021",
    "tab.activeForeground": "#DDC7A1",
    "tab.inactiveBackground": "#141617",
    "tab.inactiveForeground": "#DDC7A1A0",
    "tab.hoverBackground": "#141617",
    "tab.hoverForeground": "#DDC7A1",
    "tab.unfocusedActiveBackground": "#1D2021",
    "tab.unfocusedActiveForeground": "#DDC7A180",
    "tab.unfocusedHoverBackground": "#141617",
    "tab.unfocusedHoverForeground": "#DDC7A1",
    "tab.unfocusedInactiveForeground": "#DDC7A180",
    // * -- gutters (contains line numbers and other symbols)
    "editorGutter.background": "#1D2021",
    "editorGutter.addedBackground": "#A9B665C0",
    "editorGutter.addedSecondaryBackground": "#A9B665C0",
    "editorGutter.deletedBackground": "#EA6962C0",
    "editorGutter.deletedSecondaryBackground": "#EA6962C0",
    "editorGutter.modifiedBackground": "#7DAEA3C0",
    "editorGutter.modifiedSecondaryBackground": "#7DAEA3C0",
    // * -- hovers (references)
    "editorHoverWidget.background": "#141617",
    "editorHoverWidget.foreground": "#DDC7A1",
    "editorHoverWidget.border": "#D8A65780",
    // * -- suggest widget
    "editorSuggestWidget.background": "#141617",
    "editorSuggestWidget.foreground": "#DDC7A1",
    "editorSuggestWidget.border": "#D8A65780",
    // * -- widgets (e.g. search & replace)
    "editorWidget.background": "#141617",
    "editorWidget.border": "#D8A65780",
    "editorWidget.foreground": "#DDC7A1",
    "widget.border": "#DDC7A10C",
    "widget.shadow": "#00000000",
    // * -- minimap
    "minimap.infoHighlight": "#7DAEA3C0",
    "minimap.warningHighlight": "#D8A657C0",
    "minimap.errorHighlight": "#EA6962C0",
    "minimap.findMatchHighlight": "#DDC7A1E0",
    "minimap.selectionHighlight": "#DDC7A140",
    "minimapGutter.addedBackground": "#A9B665E0",
    "minimapGutter.deletedBackground": "#EA6962E0",
    "minimapGutter.modifiedBackground": "#7DAEA3E0",
    // * -- scroll bar (top)
    "scrollbar.background": "#00000000",
    "scrollbar.shadow": "#141617A0",
    // * -- scroll bar slider
    "scrollbarSlider.background": "#DDC7A140",
    "scrollbarSlider.hoverBackground": "#D8A65740",
    "scrollbarSlider.activeBackground": "#D8A65760",
    // * -- peek view (top to bottom, left to right)
    "peekView.border": "#D8A65780",
    "peekViewTitle.background": "#141617",
    "peekViewTitleLabel.foreground": "#DDC7A1",
    "peekViewTitleDescription.foreground": "#DDC7A1",
    "peekViewEditorGutter.background": "#141617",
    "peekViewEditor.background": "#141617",
    "peekViewResult.background": "#141617",
    "peekViewEditor.matchHighlightBackground": "#DDC7A140",
    "peekViewResult.lineForeground": "#DDC7A1C0",
    "peekViewResult.fileForeground": "#DDC7A1",
    "peekViewResult.matchHighlightBackground": "#00000000",
    "peekViewResult.selectionBackground": "#00000000",
    "peekViewResult.selectionForeground": "#DDC7A1",
    // * -- inline hints
    "editorInlayHint.background": "#00000000",
    "editorInlayHint.foreground": "#DDC7A160",
    "editorInlayHint.parameterBackground": "#00000000",
    "editorInlayHint.parameterForeground": "#DDC7A160",
    "editorInlayHint.typeBackground": "#00000000",
    "editorInlayHint.typeForeground": "#DDC7A160",
    // * -- rulers (vertical lines after X characters)
    "editorRuler.foreground": "#DDC7A10C",
    // ! git
    // * -- diff editor
    "diffEditor.diagonalFill": "#DDC7A180",
    "diffEditor.insertedTextBackground": "#A9B66520",
    "diffEditor.insertedLineBackground": "#A9B66520",
    "diffEditor.removedTextBackground": "#EA696220",
    "diffEditor.removedLineBackground": "#EA696220",
    // * -- resource decorations
    "gitDecoration.ignoredResourceForeground": "#DDC7A160", // ~~~
    "gitDecoration.untrackedResourceForeground": "#A9B665",
    "gitDecoration.addedResourceForeground": "#A9B665",
    "gitDecoration.modifiedResourceForeground": "#7DAEA3",
    "gitDecoration.stageModifiedResourceForeground": "#7DAEA3",
    "gitDecoration.renamedResourceForeground": "#89B482",
    "gitDecoration.deletedResourceForeground": "#EA6962",
    "gitDecoration.stageDeletedResourceForeground": "#EA6962",
    "gitDecoration.conflictingResourceForeground": "#D3869B",
    "gitDecoration.submoduleResourceForeground": "#DDC7A1",
    // ! Icons
    "icon.foreground": "#DDC7A1E0",
    // ! Input
    "input.background": "#00000000",
    "input.foreground": "#DDC7A1",
    "input.border": "#DDC7A180",
    "input.placeholderForeground": "#DDC7A180",
    "inputOption.activeBackground": "#D8A657",
    "inputOption.activeBorder": "#00000000",
    "inputOption.activeForeground": "#141617",
    "inputOption.hoverBackground": "#D8A65740",
    "inputValidation.infoBackground": "#00000000",
    "inputValidation.infoForeground": "#7DAEA3",
    "inputValidation.infoBorder": "#00000000",
    "inputValidation.warningBackground": "#00000000",
    "inputValidation.warningForeground": "#D8A657",
    "inputValidation.warningBorder": "#00000000",
    "inputValidation.errorBackground": "#00000000",
    "inputValidation.errorForeground": "#7DAEA3",
    "inputValidation.errorBorder": "#00000000",
    // ! Links
    "textLink.foreground": "#7DAEA3",
    "textLink.activeForeground": "#7DAEA3",
    // ! Lists
    //   -- note: especially important for the file explorer
    "list.warningForeground": "#D8A657",
    "list.errorForeground": "#EA6962",
    "list.dropBackground": "#D8A65710",
    "list.invalidItemForeground": "#EA6962",
    "tree.indentGuidesStroke": "#DDC7A180",
    // color that shows the already present text match
    "list.highlightForeground": "#D8A657",
    // hover
    "list.hoverBackground": "#D8A65710",
    "list.hoverForeground": "#DDC7A1",
    // focus on the list::selection (not the active editor item)
    "list.focusBackground": "#1D2021",
    "list.focusForeground": "#DDC7A1",
    "list.focusOutline": "#00000000",
    // focus on the list::active item in the editor
    "list.activeSelectionBackground": "#1D2021",
    "list.activeSelectionForeground": "#DDC7A1",
    "list.focusAndSelectionOutline": "#D8A65780",
    // focus not on the list::active item in the editor
    "list.inactiveSelectionBackground": "#D8A65710",
    "list.inactiveSelectionForeground": "#DDC7A1",
    // focus not on the list::last selection
    "list.inactiveFocusBackground": "#1D2021A0",
    "list.inactiveFocusOutline": "#DDC7A120",
    // ! Notifications
    "notificationCenterHeader.background": "#141617",
    "notificationCenterHeader.foreground": "#DDC7A1",
    "notifications.background": "#1D2021",
    "notifications.foreground": "#DDC7A1",
    "notifications.border": "#D8A65780",
    // ! Panel
    //   -- position: typically below the editor, holds the "Problems", "Output", etc. panes
    // * -- core
    "panel.background": "#141617",
    "panel.border": "#00000000",
    // * -- tabs
    "panelTitle.activeBorder": "#00000000",
    "panelTitle.activeForeground": "#DDC7A1",
    "panelTitle.inactiveForeground": "#DDC7A1A0",
    // * -- pane "Problems"
    "problemsInfoIcon.foreground": "#7DAEA3",
    "problemsWarningIcon.foreground": "#D8A657",
    "problemsErrorIcon.foreground": "#EA6962",
    // ! Progress Bar
    "progressBar.background": "#D8A657",
    // ! Sash
    //   -- note: divider bar to resize adjacent UI elements
    "sash.hoverBorder": "#DDC7A108",
    // ! Selections (Outside of the Editor)
    "selection.background": "#DDC7A140",
    // ! Settings
    // * -- general
    "settings.dropdownBackground": "#141617",
    "settings.dropdownBorder": "#DDC7A180",
    "settings.numberInputBackground": "#141617",
    "settings.numberInputBorder": "#DDC7A180",
    "settings.modifiedItemIndicator": "#7DAEA3",
    "settings.textInputForeground": "#A9B665",
    "settings.textInputBorder": "#DDC7A180",
    "settings.rowHoverBackground": "#DDC7A108",
    // * -- keybinding
    "keybindingTable.headerBackground": "#141617",
    "keybindingLabel.foreground": "#DDC7A1",
    "keybindingTable.rowsBackground": "#141617",
    // ! Side Bar (contains file explorer, search, etc.)
    // * -- core
    "sideBar.background": "#141617",
    "sideBar.foreground": "#DDC7A1C0", // ~~~
    "sideBar.border": "#00000000", // ~~~
    "sideBarTitle.foreground": "#DDC7A1",
    "sideBarSectionHeader.background": "#00000000",
    "sideBarSectionHeader.foreground": "#DDC7A1E0",
    // * -- extensions
    "extensionIcon.preReleaseForeground": "#D8A657",
    "extensionIcon.privateForeground": "#D8A657",
    "extensionIcon.starForeground": "#D8A657",
    "extensionIcon.verifiedForeground": "#D8A657",
    "extensionBadge.remoteBackground": "#DDC7A1",
    "extensionBadge.remoteForeground": "#141617",
    // ! Status Bar
    //   -- position: bottom-most bar
    "statusBar.background": "#141617",
    "statusBar.foreground": "#DDC7A1C0",
    "statusBar.border": "#00000000",
    "statusBarItem.hoverBackground": "#141617",
    "statusBarItem.hoverForeground": "#DDC7A1",
    "statusBarItem.activeBackground": "#141617",
    "statusBarItem.remoteBackground": "#DDC7A1",
    "statusBarItem.remoteForeground": "#141617",
    "statusBarItem.remoteHoverBackground": "#DDC7A1",
    "statusBarItem.remoteHoverForeground": "#141617",
    "statusBar.debuggingBackground": "#141617",
    "statusBar.noFolderBackground": "#141617",
    // ! Symbols
    //   -- note: symbols are aligned with semantic token colors
    // * -- standard types
    "symbolIcon.namespaceForeground": "#89B482",
    "symbolIcon.classForeground": "#7DAEA3",
    "symbolIcon.enumeratorForeground": "#7DAEA3",
    "symbolIcon.interfaceForeground": "#7DAEA3",
    "symbolIcon.structForeground": "#7DAEA3",
    "symbolIcon.typeParameterForeground": "#E78A4E",
    "symbolIcon.variableForeground": "#DDC7A1",
    "symbolIcon.propertyForeground": "#DDC7A1",
    "symbolIcon.enumeratorMemberForeground": "#DDC7A1",
    "symbolIcon.eventForeground": "#89B482",
    "symbolIcon.functionForeground": "#A9B665",
    "symbolIcon.methodForeground": "#A9B665",
    "symbolIcon.stringForeground": "#D8A657",
    "symbolIcon.keywordForeground": "#EA6962",
    "symbolIcon.numberForeground": "#DDC7A1",
    "symbolIcon.operatorForeground": "#E78A4E",
    // * -- additional types
    "symbolIcon.textForeground": "#DDC7A1",
    // ! Terminal
    "terminalOverviewRuler.border": "#00000000",
    "terminal.ansiBlack": "#141617",
    "terminal.ansiBlue": "#7DAEA3",
    "terminal.ansiBrightBlack": "#2B2A29", // ~~~
    "terminal.ansiBrightBlue": "#7DAEA3",
    "terminal.ansiBrightCyan": "#7BB674", // ~~~
    "terminal.ansiBrightGreen": "#A9B665",
    "terminal.ansiBrightMagenta": "#D3869B",
    "terminal.ansiBrightRed": "#EA6962",
    "terminal.ansiBrightWhite": "#FFE6BA", // ~~~
    "terminal.ansiBrightYellow": "#D8A657",
    "terminal.ansiCyan": "#7BB674", // ~~~
    "terminal.ansiGreen": "#A9B665",
    "terminal.ansiMagenta": "#D3869B",
    "terminal.ansiRed": "#EA6962",
    "terminal.ansiWhite": "#A39377", // ~~~
    "terminal.ansiYellow": "#D8A657",
    "terminal.background": "#1D2021",
    "terminal.foreground": "#DDC7A1",
    "terminalCursor.foreground": "#D8A657",
    // ! Testing
    // * -- icons
    "testing.iconErrored": "#EA6962",
    "testing.iconFailed": "#EA6962",
    "testing.iconPassed": "#A9B665",
    "testing.iconQueued": "#7DAEA3",
    "testing.iconSkipped": "#D3869B",
    "testing.iconUnset": "#DDC7A1",
    "testing.runAction": "#A9B665",
    // ! Text
    // * -- monospaced
    "textPreformat.foreground": "#DDC7A1",
    "textPreformat.background": "#00000000",
    // ! Title Bar
    //   -- position: top-most bar
    "titleBar.activeBackground": "#1D2021",
    "titleBar.activeForeground": "#DDC7A1",
    "titleBar.inactiveBackground": "#1D2021",
    "titleBar.inactiveForeground": "#DDC7A1"
  },
  // ! TEXTMATE TOKENS
  //   -- note: tokens are aligned with semantic token colors
  "tokenColors": [
    // standard semantic token types
    {
      "name": "namespace",
      "scope": "entity.name.namespace",
      "settings": {
        "foreground": "#89B482"
      }
    },
    {
      "name": "class",
      "scope": "entity.name.class",
      "settings": {
        "foreground": "#7DAEA3"
      }
    },
    {
      "name": "type",
      "scope": "entity.name.type,entity.name.type.enum,support.type,support.class",
      "settings": {
        "foreground": "#7DAEA3"
      }
    },
    {
      "name": "variable",
      "scope": "variable,variable.parameter,variable.language",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    {
      "name": "Property",
      "scope": "meta.attribute",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    {
      "name": "Decorator",
      "scope": "entity.name.function.decorator",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    {
      "name": "function",
      "scope": "entity.name.function,support.function,meta.function-call",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    {
      "name": "method",
      "scope": "entity.name.method",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    {
      "name": "macro",
      "scope": "entity.name.function.macro",
      "settings": {
        "foreground": "#D3869B"
      }
    },
    {
      "name": "comment",
      "scope": "comment,string.comment,punctuation.definition.comment,punctuation.definition.tag.begin,punctuation.definition.tag.end,string.quoted.docstring",
      "settings": {
        "foreground": "#DDC7A160" // ~~~
      }
    },
    {
      "name": "string",
      "scope": "string",
      "settings": {
        "foreground": "#D8A657"
      }
    },
    {
      "name": "keyword",
      "scope": "keyword,keyword.control,keyword.operator,storage,storage.modifier,storage.type",
      "settings": {
        "foreground": "#EA6962"
      }
    },
    {
      "name": "operator",
      "scope": "keyword.operator",
      "settings": {
        "foreground": "#E78A4E"
      }
    },
    // custom semantic token types
    {
      "name": "const",
      "scope": "constant,constant.language,constant.numeric",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    // * -- generic token types
    {
      "name": "Text",
      "scope": "text",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    {
      "name": "Punctuation",
      "scope": "punctuation",
      "settings": {
        "foreground": "#DDC7A1E0"
      }
    },
    {
      "name": "Separator",
      "scope": "punctuation.separator",
      "settings": {
        "foreground": "#E78A4E"
      }
    },
    {
      "name": "Toned Down Elements", // e.g. punctuation
      "scope": "punctuation.support.type.property-name",
      "settings": {
        "foreground": "#DDC7A1A0"
      }
    },
    {
      "name": "Tags",
      "scope": "entity.name.tag,entity.other.attribute-name",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    // * -- markup
    {
      "name": "Markup | Italic",
      "scope": "markup.italic",
      "settings": {
        "fontStyle": "italic"
      }
    },
    {
      "name": "Markup | Bold",
      "scope": "markup.bold",
      "settings": {
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markup | Bold Italic",
      "scope": "markup.bold markup.italic,markup.italic markup.bold",
      "settings": {
        "fontStyle": "italic bold"
      }
    },
    {
      "name": "Markup | Links",
      "scope": "markup.link,markup.underline.link",
      "settings": {
        "fontStyle": "underline"
      }
    },
    {
      "name": "Markup | Inline Raw Strings",
      "scope": "markup.inline.raw.string,markup.raw.monospace",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    // * -- languages
    // Asciidoc
    {
      "name": "Asciidoc | Heading 0",
      "scope": "markup.heading.heading-0.asciidoc",
      "settings": {
        "foreground": "#EA6962",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 1",
      "scope": "markup.heading.heading-1.asciidoc",
      "settings": {
        "foreground": "#E78A4E",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 2",
      "scope": "markup.heading.heading-2.asciidoc",
      "settings": {
        "foreground": "#D8A657",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 3",
      "scope": "markup.heading.heading-3.asciidoc",
      "settings": {
        "foreground": "#A9B665",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 4",
      "scope": "markup.heading.heading-4.asciidoc",
      "settings": {
        "foreground": "#7DAEA3",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 5",
      "scope": "markup.heading.heading-5.asciidoc",
      "settings": {
        "foreground": "#D3869B",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading Punctuation",
      "scope": "markup.heading.marker.asciidoc",
      "settings": {
        "foreground": "#DDC7A1A0"
      }
    },
    // Diff
    {
      "name": "Diff | Separator",
      "scope": "punctuation.definition.separator.diff",
      "settings": {
        "foreground": "#DDC7A1A0"
      }
    },
    {
      "name": "Diff | From-File Symbol",
      "scope": "punctuation.definition.from-file.diff",
      "settings": {
        "foreground": "#EA6962"
      }
    },
    {
      "name": "Diff | To-File Symbol",
      "scope": "punctuation.definition.to-file.diff",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    {
      "name": "Diff | From-File & To-File Name",
      "scope": "meta.diff.header.from-file,meta.diff.header.to-file",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    {
      "name": "Diff | @@",
      "scope": "meta.diff.range.context,punctuation.definition.range.diff",
      "settings": {
        "foreground": "#E78A4E"
      }
    },
    {
      "name": "Diff | Line Number",
      "scope": "meta.toc-list.line-number.diff",
      "settings": {
        "foreground": "#D3869B"
      }
    },
    {
      "name": "Diff | Deleted Line",
      "scope": "markup.deleted.diff,punctuation.definition.deleted.diff",
      "settings": {
        "foreground": "#EA6962"
      }
    },
    {
      "name": "Diff | Added Line",
      "scope": "markup.inserted.diff,punctuation.definition.inserted.diff",
      "settings": {
        "foreground": "#A9B665"
      }
    },
    {
      "name": "Diff | Changed Line",
      "scope": "markup.changed.diff,punctuation.definition.changed.diff",
      "settings": {
        "foreground": "#7DAEA3"
      }
    },
    // EditorConfig
    {
      "name": "EditorConfig | Section Title",
      "scope": "entity.name.section.group-title.editorconfig,keyword.operator.glob.wildcard.editorconfig",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    // JSON
    {
      "name": "JSON | Key",
      "scope": "support.type.property-name",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    // Markdown
    {
      "name": "Markdown | Code Fence",
      "scope": "fenced_code.block.language,punctuation.definition.markdown,punctuation.definition.raw.markdown",
      "settings": {
        "foreground": "#D3869B"
      }
    },
    {
      "name": "Markdown | Heading 1",
      "scope": "heading.1.markdown,markup.heading.setext.1.markdown",
      "settings": {
        "foreground": "#EA6962",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 2",
      "scope": "heading.2.markdown,markup.heading.setext.2.markdown",
      "settings": {
        "foreground": "#E78A4E",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 3",
      "scope": "heading.3.markdown",
      "settings": {
        "foreground": "#D8A657",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 4",
      "scope": "heading.4.markdown",
      "settings": {
        "foreground": "#A9B665",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 5",
      "scope": "heading.5.markdown",
      "settings": {
        "foreground": "#7DAEA3",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 6",
      "scope": "heading.6.markdown",
      "settings": {
        "foreground": "#D3869B",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | List",
      "scope": "punctuation.definition.list.begin.markdown",
      "settings": {
        "foreground": "#EA6962"
      }
    },
    {
      "name": "Markdown | Toned Down Elements",
      "scope": "punctuation.definition.heading.markdown,punctuation.definition.string.begin.markdown,punctuation.definition.string.end.markdown,punctuation.definition.bold.markdown,punctuation.definition.italic.markdown,punctuation.definition.quote.begin.markdown,punctuation.definition.metadata.markdown,punctuation.separator.key-value.markdown,punctuation.definition.constant.markdown,meta.separator.markdown,punctuation.definition.constant.begin.markdown,punctuation.definition.constant.end.markdown,punctuation.definition.link.markdown",
      "settings": {
        "foreground": "#DDC7A1A0"
      }
    },
    // Shell
    {
      "name": "Shell | Variable, HEREDOC & Subshell",
      "scope": "punctuation.definition.string.heredoc.delimiter.shell,punctuation.definition.string.heredoc.quote.shell,punctuation.definition.variable.shell,variable.other.special.shell,variable.other.positional.shell,variable.other.bracket.shell,punctuation.definition.subshell.single.shell,punctuation.definition.subshell.single.shell",
      "settings": {
        "foreground": "#E78A4E"
      }
    },
    {
      "name": "Shell | Dash Flag & Redirection",
      "scope": "constant.other.option",
      "settings": {
        "foreground": "#DDC7A1"
      }
    },
    {
      "name": "Shell | Builtin",
      "scope": "support.function.builtin.shell",
      "settings": {
        "foreground": "#D3869B"
      }
    },
    // YAML
    {
      "name": "YAML | Begin-of-Document ---",
      "scope": "entity.other.document.begin.yaml",
      "settings": {
        "foreground": "#E78A4E",
        "fontStyle": "bold"
      }
    }
  ]
}
`,
  "themes/vs_code.light.json": `// VS Code color scheme definition for the theme Evergruv
//
// REF https://github.com/georglauterbach/evergruv
//     https://code.visualstudio.com/api/references/theme-color
{
  "$schema": "vscode://schemas/color-theme",
  "type": "light",
  // ! SEMANTIC HIGHLIGHTING
  "semanticHighlighting": true,
  "semanticTokenColors": {
    // * -- standard token types
    // REF https://code.visualstudio.com/api/language-extensions/semantic-highlight-guide#standard-token-types-and-modifiers
    "namespace": "#35A77C",
    "class": "#3A94C5",
    "enum": "#3A94C5",
    "interface": {
      "foreground": "#3A94C5",
      "italic": true
    },
    "struct": "#3A94C5",
    "typeParameter": "#F57D26",
    "type": "#3A94C5",
    "parameter": "#5C6A72",
    "variable": "#5C6A72",
    "property": "#5C6A72",
    "enumMember": "#5C6A72",
    "decorator": "#8DA101",
    "event": "#35A77C",
    "function": "#8DA101",
    "function.async": {
      "italic": true
    },
    "method": "#8DA101",
    "method.async": {
      "italic": true
    },
    "macro": "#DF69BA",
    "label": "#DF69BA",
    "comment": "#5C6A72A0", // ~~~
    "string": "#D69A00",
    "keyword": "#F85552",
    "number": "#5C6A72",
    "regexp": "#F57D26",
    "operator": "#F57D26",
    // * -- custom token types
    "boolean": "#5C6A72",
    "builtinAttribute": "#F85552",
    "builtinType": "#3A94C5",
    "const": "#5C6A72",
    "*.deprecated": {
      "strikethrough": true
    },
    "comment.documentation": {
      "foreground": "#5C6A72C0", // ~~~
    },
    "*.documentation": {
      "bold": true,
      "italic": false
    },
    "formatSpecifier": "#F57D26",
    "key": "#DF69BA",
    "static": "#5C6A72",
    "table": "#35A77C",
    "typeAlias": "#3A94C5",
    // * -- language-specific token types
    // Rust
    "derive:rust": "#DF69BA",
    "deriveHelper:rust": "#5C6A72",
    "generic:rust": "#5C6A72",
    "lifetime:rust": "#F57D26",
  },
  // ! WORKBENCH
  "colors": {
    "foreground": "#5C6A72E0",
    "descriptionForeground": "#5C6A72E0",
    "focusBorder": "#8DA101",
    // ! Activity Bar
    //   -- note: contains symbols for file explorer, search, etc.
    "activityBar.background": "#F5F5F2",
    "activityBar.foreground": "#5C6A72",
    "activityBar.activeBackground": "#00000000",
    "activityBar.activeFocusBorder": "#00000000",
    "activityBar.activeBorder": "#00000000",
    "activityBar.inactiveForeground": "#5C6A7260",
    "activityBarBadge.background": "#8DA101",
    "activityBarBadge.foreground": "#EBEBE4",
    // ! Badges
    "badge.background": "#8DA101",
    "badge.foreground": "#EBEBE4",
    // ! Buttons
    "button.background": "#8DA101E0",
    "button.foreground": "#EBEBE4",
    "button.border": "#8DA10180",
    "button.hoverBackground": "#8DA101",
    "button.secondaryBackground": "#EBEBE4",
    "button.secondaryForeground": "#5C6A72",
    "button.secondaryBorder": "#8DA10180",
    "button.secondaryHoverBackground": "#F5F5F2",
    "button.separator": "#00000000",
    // ! Charts
    "charts.foreground": "#5C6A72",
    "charts.blue": "#3A94C5",
    "charts.green": "#8DA101",
    "charts.orange": "#F57D26",
    "charts.purple": "#DF69BA",
    "charts.red": "#F85552",
    "charts.yellow": "#D69A00",
    // ! Checkboxes
    "checkbox.background": "#EBEBE4",
    "checkbox.border": "#5C6A7280",
    "checkbox.foreground": "#8DA101",
    // ! Debugging
    // * -- editor
    "editor.stackFrameHighlightBackground": "#8DA10120",
    // * -- bar icons
    "debugIcon.startForeground": "#8DA101",
    "debugIcon.continueForeground": "#3A94C5",
    "debugIcon.pauseForeground": "#3A94C5",
    "debugIcon.stepIntoForeground": "#3A94C5",
    "debugIcon.stepOutForeground": "#3A94C5",
    "debugIcon.stepBackForeground": "#3A94C5",
    "debugIcon.stepOverForeground": "#3A94C5",
    "debugIcon.restartForeground": "#35A77C",
    "debugIcon.stopForeground": "#F85552",
    "debugIcon.disconnectForeground": "#DF69BA",
    // * -- breakpoints
    "debugIcon.breakpointUnverifiedForeground": "#F85552",
    "debugIcon.breakpointDisabledForeground": "#5C6A72",
    "debugIcon.breakpointForeground": "#8DA101",
    // * -- console
    "debugConsole.infoForeground": "#3A94C5",
    "debugConsole.warningForeground": "#D69A00",
    "debugConsole.errorForeground": "#F85552",
    "debugConsole.sourceForeground": "#5C6A72",
    // * -- tokens
    "debugTokenExpression.boolean": "#5C6A72",
    "debugTokenExpression.error": "#F85552",
    "debugTokenExpression.name": "#5C6A72",
    "debugTokenExpression.number": "#DF69BA",
    "debugTokenExpression.string": "#8DA101",
    "debugTokenExpression.value": "#5C6A72",
    "debugTokenExpression.type": "#35A77C",
    // ! Dropdown Menus
    "dropdown.background": "#EBEBE4",
    "dropdown.border": "#8DA10180",
    "dropdown.foreground": "#5C6A72",
    // ! Editor
    // * -- core
    "editor.background": "#F5F5F2",
    "editor.foreground": "#5C6A72", // applies to all editor windows
    "editorCursor.foreground": "#3A94C5", // cursor color
    "editorWhitespace.foreground": "#5C6A7220", // whitespace indicator color
    "editorLightBulb.foreground": "#D69A00", // light bulb color
    "editorLink.activeForeground": "#8DA101", // CTRL+mouse -> go to definition / declaration
    // * -- sticky scroll
    "editorStickyScroll.shadow": "#5C6A7220", // ~~~
    // * -- active lines & line numbers
    "editor.lineHighlightBackground": "#5C6A720A",
    "editor.inactiveLineHighlightBackground": "#5C6A7208",
    "editorLineNumber.activeForeground": "#5C6A72C0",
    "editorLineNumber.foreground": "#5C6A7260", // ~~~
    // * -- highlights
    // * -- -- same Word
    "editor.wordHighlightBackground": "#5C6A720C",
    "editor.wordHighlightStrongBackground": "#5C6A7220",
    // * -- -- selections
    "editor.selectionBackground": "#5C6A7220",
    "editor.selectionHighlightBackground": "#5C6A720C",
    "editor.inactiveSelectionBackground": "#5C6A720A",
    // * -- -- hover
    "editor.hoverHighlightBackground": "#5C6A7220",
    // * -- -- search (& replace)
    "editor.findMatchBackground": "#5C6A7220", // ~~~
    "editor.findMatchHighlightBackground": "#5C6A720C", // ~~~
    "editor.rangeHighlightBackground": "#8DA10120",
    "editor.findRangeHighlightBackground": "#8DA10120",
    // * -- -- brackets
    "editorBracketHighlight.foreground1": "#D69A00",
    "editorBracketHighlight.foreground2": "#8DA101",
    "editorBracketHighlight.foreground3": "#35A77C",
    "editorBracketHighlight.foreground4": "#3A94C5",
    "editorBracketHighlight.foreground5": "#DF69BA",
    "editorBracketHighlight.foreground6": "#3A94C5",
    "editorBracketMatch.background": "#5C6A7260",
    "editorBracketMatch.border": "#00000000",
    "editorBracketPairGuide.activeBackground1": "#D69A00",
    "editorBracketPairGuide.activeBackground2": "#8DA101",
    "editorBracketPairGuide.activeBackground3": "#35A77C",
    "editorBracketPairGuide.activeBackground4": "#3A94C5",
    "editorBracketPairGuide.activeBackground5": "#DF69BA",
    "editorBracketPairGuide.activeBackground6": "#3A94C5",
    "editorBracketHighlight.unexpectedBracket.foreground": "#F85552",
    // * -- breadcrumbs
    "breadcrumb.background": "#F5F5F2",
    "breadcrumb.foreground": "#5C6A72C0",
    "breadcrumb.focusForeground": "#5C6A72E0",
    "breadcrumb.activeSelectionForeground": "#5C6A72",
    "breadcrumbPicker.background": "#EBEBE4",
    // * -- hints, ..., warnings, error
    "editorHint.foreground": "#8DA101",
    "editorInfo.background": "#00000000",
    "editorInfo.foreground": "#3A94C5",
    "editorWarning.background": "#00000000",
    "editorWarning.foreground": "#D69A00",
    "editorError.background": "#00000000",
    "editorError.foreground": "#F85552",
    // * -- groups (of tabs)
    "editorGroupHeader.tabsBackground": "#EBEBE4",
    "editorGroupHeader.noTabsBackground": "#EBEBE4",
    "editorGroupHeader.border": "#F5F5F2",
    "editorGroupHeader.tabsBorder": "#F5F5F2",
    "editorGroup.border": "#5C6A720C",
    "editorGroup.focusedEmptyBorder": "#5C6A720C",
    "editorGroup.dropBackground": "#8DA10120",
    // * -- tabs
    "tab.border": "#00000000",
    "tab.activeBackground": "#F5F5F2",
    "tab.activeForeground": "#5C6A72",
    "tab.inactiveBackground": "#EBEBE4",
    "tab.inactiveForeground": "#5C6A72A0",
    "tab.hoverBackground": "#EBEBE4",
    "tab.hoverForeground": "#5C6A72",
    "tab.unfocusedActiveBackground": "#F5F5F2",
    "tab.unfocusedActiveForeground": "#5C6A7280",
    "tab.unfocusedHoverBackground": "#EBEBE4",
    "tab.unfocusedHoverForeground": "#5C6A72",
    "tab.unfocusedInactiveForeground": "#5C6A7280",
    // * -- gutters (contains line numbers and other symbols)
    "editorGutter.background": "#F5F5F2",
    "editorGutter.addedBackground": "#8DA101C0",
    "editorGutter.addedSecondaryBackground": "#8DA101C0",
    "editorGutter.deletedBackground": "#F85552C0",
    "editorGutter.deletedSecondaryBackground": "#F85552C0",
    "editorGutter.modifiedBackground": "#3A94C5C0",
    "editorGutter.modifiedSecondaryBackground": "#3A94C5C0",
    // * -- hovers (references)
    "editorHoverWidget.background": "#EBEBE4",
    "editorHoverWidget.foreground": "#5C6A72",
    "editorHoverWidget.border": "#8DA10180",
    // * -- suggest widget
    "editorSuggestWidget.background": "#EBEBE4",
    "editorSuggestWidget.foreground": "#5C6A72",
    "editorSuggestWidget.border": "#8DA10180",
    // * -- widgets (e.g. search & replace)
    "editorWidget.background": "#EBEBE4",
    "editorWidget.border": "#8DA10180",
    "editorWidget.foreground": "#5C6A72",
    "widget.border": "#5C6A720C",
    "widget.shadow": "#00000000",
    // * -- minimap
    "minimap.infoHighlight": "#3A94C5C0",
    "minimap.warningHighlight": "#D69A00C0",
    "minimap.errorHighlight": "#F85552C0",
    "minimap.findMatchHighlight": "#5C6A72E0",
    "minimap.selectionHighlight": "#5C6A7240",
    "minimapGutter.addedBackground": "#8DA101E0",
    "minimapGutter.deletedBackground": "#F85552E0",
    "minimapGutter.modifiedBackground": "#3A94C5E0",
    // * -- scroll bar (top)
    "scrollbar.background": "#00000000",
    "scrollbar.shadow": "#EBEBE4A0",
    // * -- scroll bar slider
    "scrollbarSlider.background": "#5C6A7240",
    "scrollbarSlider.hoverBackground": "#8DA10140",
    "scrollbarSlider.activeBackground": "#8DA10160",
    // * -- peek view (top to bottom, left to right)
    "peekView.border": "#8DA10180",
    "peekViewTitle.background": "#EBEBE4",
    "peekViewTitleLabel.foreground": "#5C6A72",
    "peekViewTitleDescription.foreground": "#5C6A72",
    "peekViewEditorGutter.background": "#EBEBE4",
    "peekViewEditor.background": "#EBEBE4",
    "peekViewResult.background": "#EBEBE4",
    "peekViewEditor.matchHighlightBackground": "#5C6A7240",
    "peekViewResult.lineForeground": "#5C6A72C0",
    "peekViewResult.fileForeground": "#5C6A72",
    "peekViewResult.matchHighlightBackground": "#00000000",
    "peekViewResult.selectionBackground": "#00000000",
    "peekViewResult.selectionForeground": "#5C6A72",
    // * -- inline hints
    "editorInlayHint.background": "#00000000",
    "editorInlayHint.foreground": "#5C6A7260",
    "editorInlayHint.parameterBackground": "#00000000",
    "editorInlayHint.parameterForeground": "#5C6A7260",
    "editorInlayHint.typeBackground": "#00000000",
    "editorInlayHint.typeForeground": "#5C6A7260",
    // * -- rulers (vertical lines after X characters)
    "editorRuler.foreground": "#5C6A720C",
    // ! git
    // * -- diff editor
    "diffEditor.diagonalFill": "#5C6A7280",
    "diffEditor.insertedTextBackground": "#8DA10120",
    "diffEditor.insertedLineBackground": "#8DA10120",
    "diffEditor.removedTextBackground": "#F8555220",
    "diffEditor.removedLineBackground": "#F8555220",
    // * -- resource decorations
    "gitDecoration.ignoredResourceForeground": "#5C6A72C0", // ~~~
    "gitDecoration.untrackedResourceForeground": "#8DA101",
    "gitDecoration.addedResourceForeground": "#8DA101",
    "gitDecoration.modifiedResourceForeground": "#3A94C5",
    "gitDecoration.stageModifiedResourceForeground": "#3A94C5",
    "gitDecoration.renamedResourceForeground": "#35A77C",
    "gitDecoration.deletedResourceForeground": "#F85552",
    "gitDecoration.stageDeletedResourceForeground": "#F85552",
    "gitDecoration.conflictingResourceForeground": "#DF69BA",
    "gitDecoration.submoduleResourceForeground": "#5C6A72",
    // ! Icons
    "icon.foreground": "#5C6A72E0",
    // ! Input
    "input.background": "#00000000",
    "input.foreground": "#5C6A72",
    "input.border": "#5C6A7280",
    "input.placeholderForeground": "#5C6A7280",
    "inputOption.activeBackground": "#8DA101",
    "inputOption.activeBorder": "#00000000",
    "inputOption.activeForeground": "#EBEBE4",
    "inputOption.hoverBackground": "#8DA10140",
    "inputValidation.infoBackground": "#00000000",
    "inputValidation.infoForeground": "#3A94C5",
    "inputValidation.infoBorder": "#00000000",
    "inputValidation.warningBackground": "#00000000",
    "inputValidation.warningForeground": "#D69A00",
    "inputValidation.warningBorder": "#00000000",
    "inputValidation.errorBackground": "#00000000",
    "inputValidation.errorForeground": "#3A94C5",
    "inputValidation.errorBorder": "#00000000",
    // ! Links
    "textLink.foreground": "#3A94C5",
    "textLink.activeForeground": "#3A94C5",
    // ! Lists
    //   -- note: especially important for the file explorer
    "list.warningForeground": "#D69A00",
    "list.errorForeground": "#F85552",
    "list.dropBackground": "#8DA10120",
    "list.invalidItemForeground": "#F85552",
    "tree.indentGuidesStroke": "#5C6A7280",
    // color that shows the already present text match
    "list.highlightForeground": "#8DA101",
    // hover
    "list.hoverBackground": "#8DA10120",
    "list.hoverForeground": "#5C6A72",
    // focus on the list::selection (not the active editor item)
    "list.focusBackground": "#F5F5F2",
    "list.focusForeground": "#5C6A72",
    "list.focusOutline": "#00000000",
    // focus on the list::active item in the editor
    "list.activeSelectionBackground": "#F5F5F2",
    "list.activeSelectionForeground": "#5C6A72",
    "list.focusAndSelectionOutline": "#8DA10180",
    // focus not on the list::active item in the editor
    "list.inactiveSelectionBackground": "#8DA10120",
    "list.inactiveSelectionForeground": "#5C6A72",
    // focus not on the list::last selection
    "list.inactiveFocusBackground": "#F5F5F2A0",
    "list.inactiveFocusOutline": "#5C6A7220",
    // ! Notifications
    "notificationCenterHeader.background": "#EBEBE4",
    "notificationCenterHeader.foreground": "#5C6A72",
    "notifications.background": "#F5F5F2",
    "notifications.foreground": "#5C6A72",
    "notifications.border": "#8DA10180",
    // ! Panel
    //   -- position: typically below the editor, holds the "Problems", "Output", etc. panes
    // * -- core
    "panel.background": "#EBEBE4",
    "panel.border": "#00000000",
    // * -- tabs
    "panelTitle.activeBorder": "#00000000",
    "panelTitle.activeForeground": "#5C6A72",
    "panelTitle.inactiveForeground": "#5C6A72A0",
    // * -- pane "Problems"
    "problemsInfoIcon.foreground": "#3A94C5",
    "problemsWarningIcon.foreground": "#D69A00",
    "problemsErrorIcon.foreground": "#F85552",
    // ! Progress Bar
    "progressBar.background": "#8DA101",
    // ! Sash
    //   -- note: divider bar to resize adjacent UI elements
    "sash.hoverBorder": "#5C6A7208",
    // ! Selections (Outside of the Editor)
    "selection.background": "#5C6A7240",
    // ! Settings
    // * -- general
    "settings.dropdownBackground": "#EBEBE4",
    "settings.dropdownBorder": "#5C6A7280",
    "settings.numberInputBackground": "#EBEBE4",
    "settings.numberInputBorder": "#5C6A7280",
    "settings.modifiedItemIndicator": "#3A94C5",
    "settings.textInputForeground": "#8DA101",
    "settings.textInputBorder": "#5C6A7280",
    "settings.rowHoverBackground": "#5C6A7208",
    // * -- keybinding
    "keybindingTable.headerBackground": "#EBEBE4",
    "keybindingLabel.foreground": "#5C6A72",
    "keybindingTable.rowsBackground": "#EBEBE4",
    // ! Side Bar (contains file explorer, search, etc.)
    // * -- core
    "sideBar.background": "#EBEBE4",
    "sideBar.foreground": "#5C6A72", // ~~~
    "sideBar.border": "#5C6A720C", // ~~~
    "sideBarTitle.foreground": "#5C6A72",
    "sideBarSectionHeader.background": "#00000000",
    "sideBarSectionHeader.foreground": "#5C6A72E0",
    // * -- extensions
    "extensionIcon.preReleaseForeground": "#8DA101",
    "extensionIcon.privateForeground": "#8DA101",
    "extensionIcon.starForeground": "#8DA101",
    "extensionIcon.verifiedForeground": "#8DA101",
    "extensionBadge.remoteBackground": "#5C6A72",
    "extensionBadge.remoteForeground": "#EBEBE4",
    // ! Status Bar
    //   -- position: bottom-most bar
    "statusBar.background": "#EBEBE4",
    "statusBar.foreground": "#5C6A72C0",
    "statusBar.border": "#00000000",
    "statusBarItem.hoverBackground": "#EBEBE4",
    "statusBarItem.hoverForeground": "#5C6A72",
    "statusBarItem.activeBackground": "#EBEBE4",
    "statusBarItem.remoteBackground": "#5C6A72",
    "statusBarItem.remoteForeground": "#EBEBE4",
    "statusBarItem.remoteHoverBackground": "#5C6A72",
    "statusBarItem.remoteHoverForeground": "#EBEBE4",
    "statusBar.debuggingBackground": "#EBEBE4",
    "statusBar.noFolderBackground": "#EBEBE4",
    // ! Symbols
    //   -- note: symbols are aligned with semantic token colors
    // * -- standard types
    "symbolIcon.namespaceForeground": "#35A77C",
    "symbolIcon.classForeground": "#3A94C5",
    "symbolIcon.enumeratorForeground": "#3A94C5",
    "symbolIcon.interfaceForeground": "#3A94C5",
    "symbolIcon.structForeground": "#3A94C5",
    "symbolIcon.typeParameterForeground": "#F57D26",
    "symbolIcon.variableForeground": "#5C6A72",
    "symbolIcon.propertyForeground": "#5C6A72",
    "symbolIcon.enumeratorMemberForeground": "#5C6A72",
    "symbolIcon.eventForeground": "#35A77C",
    "symbolIcon.functionForeground": "#8DA101",
    "symbolIcon.methodForeground": "#8DA101",
    "symbolIcon.stringForeground": "#D69A00",
    "symbolIcon.keywordForeground": "#F85552",
    "symbolIcon.numberForeground": "#5C6A72",
    "symbolIcon.operatorForeground": "#F57D26",
    // * -- additional types
    "symbolIcon.textForeground": "#5C6A72",
    // ! Terminal
    "terminalOverviewRuler.border": "#00000000",
    "terminal.ansiBlack": "#363E42", // ~~~
    "terminal.ansiBlue": "#3A94C5",
    "terminal.ansiBrightBlack": "#7E919C", // ~~~
    "terminal.ansiBrightBlue": "#3A94C5",
    "terminal.ansiBrightCyan": "#35A77C",
    "terminal.ansiBrightGreen": "#8DA101",
    "terminal.ansiBrightMagenta": "#DF69BA",
    "terminal.ansiBrightRed": "#F85552",
    "terminal.ansiBrightWhite": "#FCFCFA", // ~~~
    "terminal.ansiBrightYellow": "#D69A00",
    "terminal.ansiCyan": "#35A77C",
    "terminal.ansiGreen": "#8DA101",
    "terminal.ansiMagenta": "#DF69BA",
    "terminal.ansiRed": "#F85552",
    "terminal.ansiWhite": "#999997", // ~~~
    "terminal.ansiYellow": "#D69A00",
    "terminal.background": "#F5F5F2",
    "terminal.foreground": "#5C6A72",
    "terminalCursor.foreground": "#8DA101",
    // ! Testing
    // * -- icons
    "testing.iconErrored": "#F85552",
    "testing.iconFailed": "#F85552",
    "testing.iconPassed": "#8DA101",
    "testing.iconQueued": "#3A94C5",
    "testing.iconSkipped": "#DF69BA",
    "testing.iconUnset": "#5C6A72",
    "testing.runAction": "#8DA101",
    // ! Text
    // * -- monospaced
    "textPreformat.foreground": "#5C6A72",
    "textPreformat.background": "#00000000",
    // ! Title Bar
    //   -- position: top-most bar
    "titleBar.activeBackground": "#F5F5F2",
    "titleBar.activeForeground": "#5C6A72",
    "titleBar.inactiveBackground": "#F5F5F2",
    "titleBar.inactiveForeground": "#5C6A72"
  },
  // ! TEXTMATE TOKENS
  //   -- note: tokens are aligned with semantic token colors
  "tokenColors": [
    // standard semantic token types
    {
      "name": "namespace",
      "scope": "entity.name.namespace",
      "settings": {
        "foreground": "#35A77C"
      }
    },
    {
      "name": "class",
      "scope": "entity.name.class",
      "settings": {
        "foreground": "#3A94C5"
      }
    },
    {
      "name": "type",
      "scope": "entity.name.type,entity.name.type.enum,support.type,support.class",
      "settings": {
        "foreground": "#3A94C5"
      }
    },
    {
      "name": "variable",
      "scope": "variable,variable.parameter,variable.language",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    {
      "name": "Property",
      "scope": "meta.attribute",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    {
      "name": "Decorator",
      "scope": "entity.name.function.decorator",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    {
      "name": "function",
      "scope": "entity.name.function,support.function,meta.function-call",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    {
      "name": "method",
      "scope": "entity.name.method",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    {
      "name": "macro",
      "scope": "entity.name.function.macro",
      "settings": {
        "foreground": "#DF69BA"
      }
    },
    {
      "name": "comment",
      "scope": "comment,string.comment,punctuation.definition.comment,punctuation.definition.tag.begin,punctuation.definition.tag.end,string.quoted.docstring",
      "settings": {
        "foreground": "#5C6A72A0" // ~~~
      }
    },
    {
      "name": "string",
      "scope": "string",
      "settings": {
        "foreground": "#D69A00"
      }
    },
    {
      "name": "keyword",
      "scope": "keyword,keyword.control,keyword.operator,storage,storage.modifier,storage.type",
      "settings": {
        "foreground": "#F85552"
      }
    },
    {
      "name": "operator",
      "scope": "keyword.operator",
      "settings": {
        "foreground": "#F57D26"
      }
    },
    // custom semantic token types
    {
      "name": "const",
      "scope": "constant,constant.language,constant.numeric",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    // * -- generic token types
    {
      "name": "Text",
      "scope": "text",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    {
      "name": "Punctuation",
      "scope": "punctuation",
      "settings": {
        "foreground": "#5C6A72E0"
      }
    },
    {
      "name": "Separator",
      "scope": "punctuation.separator",
      "settings": {
        "foreground": "#F57D26"
      }
    },
    {
      "name": "Toned Down Elements", // e.g. punctuation
      "scope": "punctuation.support.type.property-name",
      "settings": {
        "foreground": "#5C6A72A0"
      }
    },
    {
      "name": "Tags",
      "scope": "entity.name.tag,entity.other.attribute-name",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    // * -- markup
    {
      "name": "Markup | Italic",
      "scope": "markup.italic",
      "settings": {
        "fontStyle": "italic"
      }
    },
    {
      "name": "Markup | Bold",
      "scope": "markup.bold",
      "settings": {
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markup | Bold Italic",
      "scope": "markup.bold markup.italic,markup.italic markup.bold",
      "settings": {
        "fontStyle": "italic bold"
      }
    },
    {
      "name": "Markup | Links",
      "scope": "markup.link,markup.underline.link",
      "settings": {
        "fontStyle": "underline"
      }
    },
    {
      "name": "Markup | Inline Raw Strings",
      "scope": "markup.inline.raw.string,markup.raw.monospace",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    // * -- languages
    // Asciidoc
    {
      "name": "Asciidoc | Heading 0",
      "scope": "markup.heading.heading-0.asciidoc",
      "settings": {
        "foreground": "#F85552",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 1",
      "scope": "markup.heading.heading-1.asciidoc",
      "settings": {
        "foreground": "#F57D26",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 2",
      "scope": "markup.heading.heading-2.asciidoc",
      "settings": {
        "foreground": "#D69A00",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 3",
      "scope": "markup.heading.heading-3.asciidoc",
      "settings": {
        "foreground": "#8DA101",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 4",
      "scope": "markup.heading.heading-4.asciidoc",
      "settings": {
        "foreground": "#3A94C5",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading 5",
      "scope": "markup.heading.heading-5.asciidoc",
      "settings": {
        "foreground": "#DF69BA",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Asciidoc | Heading Punctuation",
      "scope": "markup.heading.marker.asciidoc",
      "settings": {
        "foreground": "#5C6A72A0"
      }
    },
    // Diff
    {
      "name": "Diff | Separator",
      "scope": "punctuation.definition.separator.diff",
      "settings": {
        "foreground": "#5C6A72A0"
      }
    },
    {
      "name": "Diff | From-File Symbol",
      "scope": "punctuation.definition.from-file.diff",
      "settings": {
        "foreground": "#F85552"
      }
    },
    {
      "name": "Diff | To-File Symbol",
      "scope": "punctuation.definition.to-file.diff",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    {
      "name": "Diff | From-File & To-File Name",
      "scope": "meta.diff.header.from-file,meta.diff.header.to-file",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    {
      "name": "Diff | @@",
      "scope": "meta.diff.range.context,punctuation.definition.range.diff",
      "settings": {
        "foreground": "#F57D26"
      }
    },
    {
      "name": "Diff | Line Number",
      "scope": "meta.toc-list.line-number.diff",
      "settings": {
        "foreground": "#DF69BA"
      }
    },
    {
      "name": "Diff | Deleted Line",
      "scope": "markup.deleted.diff,punctuation.definition.deleted.diff",
      "settings": {
        "foreground": "#F85552"
      }
    },
    {
      "name": "Diff | Added Line",
      "scope": "markup.inserted.diff,punctuation.definition.inserted.diff",
      "settings": {
        "foreground": "#8DA101"
      }
    },
    {
      "name": "Diff | Changed Line",
      "scope": "markup.changed.diff,punctuation.definition.changed.diff",
      "settings": {
        "foreground": "#3A94C5"
      }
    },
    // EditorConfig
    {
      "name": "EditorConfig | Section Title",
      "scope": "entity.name.section.group-title.editorconfig,keyword.operator.glob.wildcard.editorconfig",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    // JSON
    {
      "name": "JSON | Key",
      "scope": "support.type.property-name",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    // Markdown
    {
      "name": "Markdown | Code Fence",
      "scope": "fenced_code.block.language,punctuation.definition.markdown,punctuation.definition.raw.markdown",
      "settings": {
        "foreground": "#DF69BA"
      }
    },
    {
      "name": "Markdown | Heading 1",
      "scope": "heading.1.markdown,markup.heading.setext.1.markdown",
      "settings": {
        "foreground": "#F85552",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 2",
      "scope": "heading.2.markdown,markup.heading.setext.2.markdown",
      "settings": {
        "foreground": "#F57D26",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 3",
      "scope": "heading.3.markdown",
      "settings": {
        "foreground": "#D69A00",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 4",
      "scope": "heading.4.markdown",
      "settings": {
        "foreground": "#8DA101",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 5",
      "scope": "heading.5.markdown",
      "settings": {
        "foreground": "#3A94C5",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | Heading 6",
      "scope": "heading.6.markdown",
      "settings": {
        "foreground": "#DF69BA",
        "fontStyle": "bold"
      }
    },
    {
      "name": "Markdown | List",
      "scope": "punctuation.definition.list.begin.markdown",
      "settings": {
        "foreground": "#F85552"
      }
    },
    {
      "name": "Markdown | Toned Down Elements",
      "scope": "punctuation.definition.heading.markdown,punctuation.definition.string.begin.markdown,punctuation.definition.string.end.markdown,punctuation.definition.bold.markdown,punctuation.definition.italic.markdown,punctuation.definition.quote.begin.markdown,punctuation.definition.metadata.markdown,punctuation.separator.key-value.markdown,punctuation.definition.constant.markdown,meta.separator.markdown,punctuation.definition.constant.begin.markdown,punctuation.definition.constant.end.markdown,punctuation.definition.link.markdown",
      "settings": {
        "foreground": "#5C6A72A0"
      }
    },
    // Shell
    {
      "name": "Shell | Variable, HEREDOC & Subshell",
      "scope": "punctuation.definition.string.heredoc.delimiter.shell,punctuation.definition.string.heredoc.quote.shell,punctuation.definition.variable.shell,variable.other.special.shell,variable.other.positional.shell,variable.other.bracket.shell,punctuation.definition.subshell.single.shell,punctuation.definition.subshell.single.shell",
      "settings": {
        "foreground": "#F57D26"
      }
    },
    {
      "name": "Shell | Dash Flag & Redirection",
      "scope": "constant.other.option",
      "settings": {
        "foreground": "#5C6A72"
      }
    },
    {
      "name": "Shell | Builtin",
      "scope": "support.function.builtin.shell",
      "settings": {
        "foreground": "#DF69BA"
      }
    },
    // YAML
    {
      "name": "YAML | Begin-of-Document ---",
      "scope": "entity.other.document.begin.yaml",
      "settings": {
        "foreground": "#F57D26",
        "fontStyle": "bold"
      }
    }
  ]
}
`,
};
