import type { MessageKey } from '../i18n';

// Simplified Chinese dictionary (#63). Partial by design: any key missing here falls
// back to the English pivot at runtime, so translations can safely lag behind en.ts.
export const zhCN: Partial<Record<MessageKey, string>> = {
  // Sidebar navigation & footer
  'nav.dashboard': '仪表盘',
  'nav.snippets': '代码片段',
  'nav.assistant': '助手',
  'nav.sftp': 'SFTP',
  'nav.terminal': '终端',
  'sidebar.expand': '展开侧边栏 (⌘B)',
  'sidebar.collapse': '收起侧边栏 (⌘B)',
  'footer.commandPalette': '命令面板 (⌘K)',
  'footer.support': '支持 ValkyrieSSH',
  'footer.settings': '设置',

  // Dashboard screen
  'dashboard.title': '仪表盘',
  'dashboard.deleteHost': '删除主机',

  // Settings screen
  'settings.heading': '设置',
  'settings.language': '语言',
  'settings.languageHint': '界面语言。手动选择会覆盖浏览器语言检测。',
  'settings.appearance': '外观',
  'settings.theme': '主题',
  'settings.themeHint': '与侧边栏的主题切换按钮保持同步。',
  'settings.light': '浅色',
  'settings.dark': '深色',
  'settings.terminalFont': '终端字体',
  'settings.resetDefaults': '恢复默认',
  'settings.fontFamily': '字体系列',
  'settings.fontFamilyHint': '任意已安装的等宽字体名称（Nerd Font 图标回退仍然生效）。',
  'settings.fontFamilyPlaceholder': '默认系统等宽字体',
  'settings.fontSize': '字号',
  'settings.fontSizeHint': '实时应用于所有已打开的终端标签和分屏窗格。',
  'settings.decreaseFontSize': '减小终端字号',
  'settings.increaseFontSize': '增大终端字号',
  'settings.privacy': '隐私',
  'settings.streamerMode': '串流模式',
  'settings.copyPaste': '复制与粘贴',
  'settings.rightClick': '鼠标右键',
  'settings.dashboardSection': '仪表盘',
  'settings.autoRefresh': '自动刷新间隔',
  'settings.notificationDismiss': '通知自动关闭',
  'settings.confirmations': '操作确认',
  'settings.window': '窗口',
  'settings.fileEditing': '文件编辑',
  'settings.updates': '更新',
  'settings.checkOnStartup': '启动时检查更新',
  'settings.manualCheck': '手动检查',
  'settings.about': '关于',
  'settings.version': '版本'
};