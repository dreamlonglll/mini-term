export const appLink = {
  zh: {
    open: "在 App 中打开",
    download: "下载 App",
    downloadIos: "下载 App（需自签安装）",
    notOpened: "没打开？",
    notOpenedDownload: "去下载",
    notOpenedDownloadIos: "去下载（需自签安装）",
    banner: {
      title: "试试 mini-term App",
      body: "原生 App 能完整回看终端历史，Android 版还会推送 AI 完成通知。首次使用需在桌面端「移动端」面板扫码配对。",
      dismiss: "关闭，7 天内不再提示",
    },
    terminal: {
      hint: "网页版只能回看最近一屏左右，完整回看请用 App",
    },
  },
  en: {
    open: "Open in App",
    download: "Get the App",
    downloadIos: "Get the App (self-signed install)",
    notOpened: "Didn't open?",
    notOpenedDownload: "Download it",
    notOpenedDownloadIos: "Download (self-signed install)",
    banner: {
      title: "Try the mini-term App",
      body: "The native App keeps the full terminal scrollback, and on Android it notifies you when AI finishes. First time? Scan the QR code from the desktop \"Mobile\" panel to pair.",
      dismiss: "Dismiss for 7 days",
    },
    terminal: {
      hint: "The web view only keeps about one screen of history. Open the App for full scrollback.",
    },
  },
} as const;
