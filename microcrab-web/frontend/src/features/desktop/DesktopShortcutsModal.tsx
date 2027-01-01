const SHORTCUT_ITEMS: { action: string; keys: string }[] = [
  { action: "新建会话", keys: "Mod + N" },
  { action: "搜索会话与内容", keys: "Mod + K" },
  { action: "打开任务总览", keys: "Mod + Shift + T" },
  { action: "展开 / 收起左侧栏", keys: "Mod + B" },
  { action: "展开 / 收起检查器", keys: "Mod + I / Mod + \\" },
  { action: "切换检查器标签（1–5）", keys: "Mod + 1 … Mod + 5" },
  { action: "聚焦输入框", keys: "Mod + L" },
  { action: "停止当前会话", keys: "Mod + ." },
  { action: "打开设置", keys: "Mod + ," },
  { action: "查看快捷键", keys: "Mod + /" },
  { action: "差异视图：上一处 / 下一处变更", keys: "Alt + ↑ / Alt + ↓" },
  { action: "关闭浮层", keys: "Esc" },
];

export function DesktopShortcutsModal({ onClose }: { onClose: () => void }) {
  return (
    <div
      className="mc-desk-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="快捷键"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="mc-desk-modal mc-desk-shortcuts-modal">
        <div className="mc-desk-modal-head">
          <h3>快捷键</h3>
          <button type="button" className="mc-desk-icon-btn" onClick={onClose} aria-label="关闭">
            ×
          </button>
        </div>
        <div className="mc-desk-shortcuts-list">
          {SHORTCUT_ITEMS.map((item) => (
            <div key={item.action} className="mc-desk-shortcut-row">
              <span>{item.action}</span>
              <kbd className="mc-desk-kbd">{item.keys}</kbd>
            </div>
          ))}
        </div>
        <p className="mc-desk-muted">Mod 在 macOS 上为 Cmd，在 Windows / Linux 上为 Ctrl。</p>
      </div>
    </div>
  );
}
