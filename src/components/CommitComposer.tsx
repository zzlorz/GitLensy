import type { KeyboardEvent } from "react";
import { GitCommit, Loader2, Pencil, FolderSync } from "lucide-react";
import { useI18n } from "../i18n";

interface CommitComposerProps {
  message: string;
  onMessageChange: (value: string) => void;
  onKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => void;
  onCommit: () => void;
  amendMode: boolean;
  onToggleAmend: () => void;
  committing: boolean;
  hasCommits: boolean;
  stagedCount: number;
  isMac: boolean;
  /** 是否显示「同步到远程」按钮（提交后暂存区为空且本地领先远程时） */
  showSync: boolean;
  /** 同步到远程仓库 */
  onSync: () => void;
  /** 正在同步 */
  syncing: boolean;
  /** 待推送的提交数 */
  syncAhead: number;
}

/** 嵌入在提交记录栏「暂存区变更」下方的 Commit 输入与操作区 */
export default function CommitComposer({
  message,
  onMessageChange,
  onKeyDown,
  onCommit,
  amendMode,
  onToggleAmend,
  committing,
  hasCommits,
  stagedCount,
  isMac,
  showSync,
  onSync,
  syncing,
  syncAhead,
}: CommitComposerProps) {
  const { t } = useI18n();
  const shortcut = isMac ? "⌘+Enter" : "Ctrl+Enter";
  const trimmed = message.trim();
  const canCommit = amendMode
    ? trimmed.length > 0 || stagedCount > 0
    : trimmed.length > 0 && stagedCount > 0;

  const submitLabel = committing
    ? t("uncommittedPanel.committing")
    : amendMode
      ? t("uncommittedPanel.commitAmendBtn")
      : t("uncommittedPanel.commitBtn");

  return (
    <div className="sidebar-commit-panel">
      <div className={`sidebar-commit-box ${amendMode ? "amend-mode" : ""}`}>
        <textarea
          className="sidebar-commit-textarea"
          placeholder={
            amendMode
              ? t("uncommittedPanel.amendPlaceholder")
              : stagedCount === 0
                ? t("uncommittedPanel.commitPlaceholderEmpty", { key: shortcut })
                : t("uncommittedPanel.commitPlaceholder", { key: shortcut })
          }
          value={message}
          onChange={(e) => onMessageChange(e.target.value)}
          onKeyDown={onKeyDown}
          rows={3}
          spellCheck={false}
        />

        <div className="sidebar-commit-toolbar">
          <button
            type="button"
            className={`sidebar-commit-amend-btn ${amendMode ? "active" : ""}`}
            onClick={onToggleAmend}
            disabled={committing || !hasCommits}
            title={
              !hasCommits
                ? t("uncommittedPanel.amendDisabledNoCommit")
                : amendMode
                  ? t("uncommittedPanel.amendExitTooltip")
                  : t("uncommittedPanel.amendTooltip")
            }
          >
            <Pencil size={12} />
            <span>{t("uncommittedPanel.amendBtn")}</span>
          </button>

          <button
            type="button"
            className="sidebar-commit-submit-btn"
            onClick={onCommit}
            disabled={committing || !canCommit}
            title={
              amendMode
                ? stagedCount === 0
                  ? t("uncommittedPanel.commitBtnAmendMsgOnlyTooltip")
                  : t("uncommittedPanel.commitBtnAmendTooltip", { count: stagedCount, shortcut })
                : stagedCount === 0
                  ? t("uncommittedPanel.commitBtnEmptyStageTooltip")
                  : !trimmed
                    ? t("uncommittedPanel.commitBtnInputPrompt")
                    : t("uncommittedPanel.commitBtnNormalTooltip", { count: stagedCount, shortcut })
            }
          >
            {committing ? (
              <Loader2 size={13} className="spin" />
            ) : amendMode ? (
              <Pencil size={13} />
            ) : (
              <GitCommit size={13} />
            )}
            <span className="sidebar-commit-submit-label">{submitLabel}</span>
            {stagedCount > 0 && (
              <span
                className="sidebar-commit-count"
                title={t("uncommittedPanel.filesStagedBadge", {
                  count: stagedCount,
                  shortcut: isMac ? "⌘↵" : "Ctrl+↵",
                })}
              >
                {stagedCount}
              </span>
            )}
          </button>

          {/* 提交后（暂存区为空且本地领先远程）在提交按钮后面显示同步按钮 */}
          {showSync && (
            <button
              type="button"
              className="sidebar-commit-sync-btn"
              onClick={onSync}
              disabled={syncing}
              title={t("uncommittedPanel.syncTooltip")}
            >
              <FolderSync size={13} />
              <span className="sidebar-commit-sync-label">
                {syncing ? t("uncommittedPanel.syncing") : t("uncommittedPanel.syncChanges")}
              </span>
              {syncAhead > 0 && (
                <span
                  className="sidebar-commit-sync-count"
                  title={t("uncommittedPanel.syncAheadTooltip", { count: syncAhead })}
                >
                  {syncAhead}
                </span>
              )}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
