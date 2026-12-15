// English pivot dictionary (#63): the source of truth for every message id. The key
// set here defines the `MessageKey` union, so a new string is ONE line in this file
// plus (optionally) one line per other language — nothing else changes. Coverage so
// far is the app shell only: sidebar nav/footer, the Settings page, Dashboard headings.
export const en = {
  // Sidebar navigation & footer (Sidebar.svelte)
  'nav.dashboard': 'Dashboard',
  'nav.snippets': 'Snippets',
  'nav.assistant': 'Assistant',
  'nav.sftp': 'SFTP',
  'nav.terminal': 'Terminal',
  'sidebar.expand': 'Expand sidebar (⌘B)',
  'sidebar.collapse': 'Collapse sidebar (⌘B)',
  'footer.commandPalette': 'Command palette (⌘K)',
  'footer.support': 'Support ValkyrieSSH',
  'footer.settings': 'Settings',

  // Dashboard screen (Dashboard.svelte)
  'dashboard.title': 'Dashboard',
  'dashboard.deleteHost': 'Delete host',

  // Settings screen (Settings.svelte)
  'settings.heading': 'Settings',
  'settings.language': 'Language',
  'settings.languageHint': 'Interface language. Your manual choice overrides browser detection.',
  'settings.appearance': 'Appearance',
  'settings.theme': 'Theme',
  'settings.themeHint': 'Mirrors the sidebar toggle.',
  'settings.light': 'Light',
  'settings.dark': 'Dark',
  'settings.terminalFont': 'Terminal font',
  'settings.resetDefaults': 'Reset defaults',
  'settings.fontFamily': 'Font family',
  'settings.fontFamilyHint': 'Any installed monospace font name (Nerd Font icon fallbacks stay active).',
  'settings.fontFamilyPlaceholder': 'Default system monospace',
  'settings.fontSize': 'Font size',
  'settings.fontSizeHint': 'Applies live to all open terminal tabs and split panes.',
  'settings.decreaseFontSize': 'Decrease terminal font size',
  'settings.increaseFontSize': 'Increase terminal font size',
  'settings.privacy': 'Privacy',
  'settings.streamerMode': 'Streamer mode',
  'settings.copyPaste': 'Copy & paste',
  'settings.rightClick': 'Right-click',
  'settings.dashboardSection': 'Dashboard',
  'settings.autoRefresh': 'Auto-refresh interval',
  'settings.notificationDismiss': 'Notification auto-dismiss',
  'settings.confirmations': 'Confirmations',
  'settings.window': 'Window',
  'settings.fileEditing': 'File Editing',
  'settings.updates': 'Updates',
  'settings.checkOnStartup': 'Check for updates on startup',
  'settings.manualCheck': 'Manual check',
  'settings.about': 'About',
  'settings.version': 'Version'
} as const;