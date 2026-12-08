import type { KeyboardEvent } from "react";
import { GitCommit, Loader2, Pencil } from "lucide-react";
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
}: CommitComposerProps) {
  const { t } = useI18n();
  const shortcut = isMac ? "⌘+Enter" : "Ctrl+Enter";
  const shortKey = isMac ? "⌘↵" : "Ctrl+↵";
  const trimmed = message.trim();
  const canCommit = amendMode
    ? trimmed.length > 0 || stagedCount > 0
    : trimmed.length > 0 && stagedCount > 0;

  return (
    <div className="sidebar-commit-panel">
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
        rows={2}
        spellCheck={false}
      />

      <div className="sidebar-commit-actions">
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
          <div className="sidebar-commit-submit-main">
            {committing ? (
              <Loader2 size={13} className="spin" />
            ) : amendMode ? (
              <Pencil size={13} />
            ) : (
              <GitCommit size={13} />
            )}
            <span>
              {committing
                ? t("uncommittedPanel.committing")
                : amendMode
                  ? t("uncommittedPanel.commitAmendBtn")
                  : t("uncommittedPanel.commitBtn")}
            </span>
          </div>
          {stagedCount > 0 ? (
            <span className="sidebar-commit-submit-badge">
              {t("uncommittedPanel.filesStagedBadge", {
                count: stagedCount,
                shortcut: shortKey,
              })}
            </span>
          ) : (
            <span className="sidebar-commit-submit-badge muted">
              {amendMode ? t("uncommittedPanel.amendReuseBadge") : t("uncommittedPanel.stageEmptyBadge")}
            </span>
          )}
        </button>
      </div>
    </div>
  );
}
