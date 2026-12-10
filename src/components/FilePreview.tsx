import { useState, useEffect, useRef, useMemo } from "react";
import { readTextFile, readFile, stat } from "@tauri-apps/plugin-fs";
import {
  FileText,
  Image as ImageIcon,
  Loader2,
  AlertTriangle,
  FileQuestion,
  X,
  ExternalLink,
  ChevronDown,
  Copy,
  Check,
  Diff,
  WrapText,
  Maximize2,
  Minimize2,
  Save,
} from "lucide-react";
import { getFileDiff, openPath, writeFileContent } from "../api/tauri";
import type { OpenMethod } from "../api/tauri";
import type { ChangedFile, DiffView, FileDiff } from "../types";
import { ensureHighlightTheme, getExtension, highlightCode } from "../lib/highlight";
import { useI18n } from "../i18n";

interface Props {
  fullPath: string;
  relPath: string;
  /** 该文件在 Git 中的变更信息；为 null 表示没有变更，不标注 */
  change?: ChangedFile | null;
  /** 关闭预览回调（在文件夹树文件预览时提供） */
  onClose?: () => void;
  /** 切换到变更对比模式（当文件存在 Git 变更时提供） */
  onSwitchToDiff?: () => void;
  /** 保存时回调（用于抑制文件监听引发的全局刷新） */
  onSaved?: () => void;
  /** 退出编辑或关闭预览时回调（此时再静默同步变更列表） */
  onEditEnd?: () => void;
}

// 文本文件扩展名（有高亮或需要纯文本展示）
const TEXT_EXTENSIONS = new Set([
  "txt", "md", "markdown", "log", "json", "yaml", "yml", "toml", "ini", "cfg", "conf", "properties",
  "xml", "html", "htm", "css", "scss", "sass", "less",
  "js", "jsx", "ts", "tsx", "mjs", "cjs",
  "py", "pyw", "rb", "php", "java", "c", "h", "cpp", "cc", "hpp", "cs", "go", "rs", "swift", "kt", "kts",
  "sh", "bash", "zsh", "fish", "bat", "cmd", "ps1", "psm1",
  "sql", "graphql", "gql",
  "vue", "svelte",
  "env", "gitignore", "gitattributes", "editorconfig",
  "cmake", "gradle",
  "lock", "svg", "dockerfile", "nginx",
]);

// 图片扩展名
const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "tiff", "tif", "avif"]);

const MAX_TEXT_SIZE = 512 * 1024;
const MAX_IMAGE_SIZE = 10 * 1024 * 1024;

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

interface BlockLine {
  num: number;
  text: string;
}

/** 连续的删除 + 新增构成一个变更块 */
interface ChangeBlock {
  oldLines: BlockLine[];
  newLines: BlockLine[];
  hasOld: boolean;
}

interface ChangeMap {
  blocks: ChangeBlock[];
  /** 新文件行号 -> 变更块下标 */
  lineToBlock: Map<number, number>;
}

/** 把 Git Diff 的 hunk 拆成变更块，并建立新文件行号索引 */
function buildChangeMap(diff: FileDiff): ChangeMap {
  const blocks: ChangeBlock[] = [];
  const lineToBlock = new Map<number, number>();

  for (const hunk of diff.hunks) {
    let oldLines: BlockLine[] = [];
    let newLines: BlockLine[] = [];

    const flush = () => {
      if (oldLines.length === 0 && newLines.length === 0) return;
      const blockIndex = blocks.length;
      blocks.push({ oldLines, newLines, hasOld: oldLines.length > 0 });
      for (const line of newLines) lineToBlock.set(line.num, blockIndex);
      oldLines = [];
      newLines = [];
    };

    for (const line of hunk.lines) {
      if (line.type === "context") {
        // 上下文行说明一个变更块结束
        flush();
      } else if (line.type === "remove") {
        if (newLines.length > 0) flush();
        oldLines.push({ num: line.old_line_number, text: line.content });
      } else if (line.type === "add") {
        newLines.push({ num: line.new_line_number, text: line.content });
      }
    }
    flush();
  }

  return { blocks, lineToBlock };
}

/**
 * 把整段高亮 HTML 按行切分。
 * 跨行的 <span> 会在行尾闭合、在下一行开头重新打开，保证每行结构完整。
 */
function splitHighlightedLines(html: string): string[] {
  const parts = html.split("\n");
  const lines: string[] = [];
  const openStack: string[] = [];
  const tagRe = /<span[^>]*>|<\/span>/g;

  for (const part of parts) {
    const carried = openStack.join("");
    tagRe.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = tagRe.exec(part)) !== null) {
      if (match[0] === "</span>") {
        openStack.pop();
      } else {
        openStack.push(match[0]);
      }
    }
    lines.push(carried + part + "</span>".repeat(openStack.length));
  }

  return lines;
}

export default function FilePreview({
  fullPath,
  relPath,
  change,
  onClose,
  onSwitchToDiff,
  onSaved,
  onEditEnd,
}: Props) {
  const { t } = useI18n();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [fileSize, setFileSize] = useState<number>(0);
  const [content, setContent] = useState<string | null>(null);       // 原始文本
  const [highlighted, setHighlighted] = useState<string | null>(null); // 高亮后 HTML
  const [imageUrl, setImageUrl] = useState<string | null>(null);
  const [imageDimensions, setImageDimensions] = useState<{ w: number; h: number } | null>(null);
  const [imageZoom, setImageZoom] = useState<"fit" | "original">("fit");
  const [isTruncated, setIsTruncated] = useState(false);
  const [highlightLang, setHighlightLang] = useState<string | null>(null);
  const [fileType, setFileType] = useState<"text" | "image" | "binary" | "unknown">("unknown");
  const [changeMap, setChangeMap] = useState<ChangeMap>({ blocks: [], lineToBlock: new Map() });
  const [popover, setPopover] = useState<{ block: ChangeBlock; x: number; y: number } | null>(null);
  const [copiedPath, setCopiedPath] = useState(false);
  const [copiedContent, setCopiedContent] = useState(false);
  const [wrapLines, setWrapLines] = useState(false);
  const [openMenuOpen, setOpenMenuOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [savedFlash, setSavedFlash] = useState(false);
  const openMenuRef = useRef<HTMLDivElement>(null);
  const objectUrlRef = useRef<string | null>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const savedFlashTimerRef = useRef<number | null>(null);
  /** 本次编辑期间是否成功保存过（退出编辑时据此决定是否刷新变更列表） */
  const savedSinceEditRef = useRef(false);
  const onEditEndRef = useRef(onEditEnd);
  onEditEndRef.current = onEditEnd;

  const openMethods: { id: OpenMethod; label: string }[] = useMemo(
    () => [
      { id: "editor", label: t("openMethods.editor") },
      { id: "explorer", label: t("openMethods.explorer") },
      { id: "system", label: t("openMethods.system") },
    ],
    [t],
  );

  // 每次切换文件关闭「打开方式」下拉
  useEffect(() => {
    setOpenMenuOpen(false);
  }, [fullPath]);

  // 切换文件时退出编辑状态，避免把上一个文件的内容写到新文件
  useEffect(() => {
    if (savedSinceEditRef.current) {
      savedSinceEditRef.current = false;
      onEditEndRef.current?.();
    }
    setEditing(false);
    setDraft("");
    setSaving(false);
    setSaveError(null);
    setSavedFlash(false);
    if (savedFlashTimerRef.current !== null) {
      window.clearTimeout(savedFlashTimerRef.current);
      savedFlashTimerRef.current = null;
    }
  }, [fullPath]);

  useEffect(() => {
    return () => {
      if (savedFlashTimerRef.current !== null) {
        window.clearTimeout(savedFlashTimerRef.current);
      }
    };
  }, []);

  // 点击外部关闭「打开方式」下拉
  useEffect(() => {
    if (!openMenuOpen) return;
    const handleClick = (e: MouseEvent) => {
      if (openMenuRef.current && !openMenuRef.current.contains(e.target as Node)) {
        setOpenMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", handleClick);
    return () => document.removeEventListener("mousedown", handleClick);
  }, [openMenuOpen]);

  const handleOpenWith = async (method: OpenMethod) => {
    setOpenMenuOpen(false);
    try {
      await openPath(fullPath, method);
    } catch (e) {
      window.alert(e instanceof Error ? e.message : String(e));
    }
  };

  // 高亮主题由共享模块统一注入并跟随 data-theme 切换
  useEffect(() => {
    ensureHighlightTheme();
  }, []);

  useEffect(() => {
    return () => {
      if (objectUrlRef.current) {
        URL.revokeObjectURL(objectUrlRef.current);
        objectUrlRef.current = null;
      }
    };
  }, []);

  // 文本内容变化时做高亮（编辑期间跳过，避免保存瞬间对整篇内容重新高亮造成卡顿）
  useEffect(() => {
    if (content === null) {
      setHighlighted(null);
      setHighlightLang(null);
      return;
    }
    if (editing) return;
    const ext = getExtension(fullPath);
    const { html, language } = highlightCode(content, ext);
    setHighlighted(html);
    setHighlightLang(language);
  }, [content, fullPath, editing]);

  // 加载该文件相对索引/工作区的变更，用于标注变更行
  useEffect(() => {
    setChangeMap({ blocks: [], lineToBlock: new Map() });
    setPopover(null);
    if (!change || fileType !== "text" || change.status === "conflict") return;

    // 工作区内容对应 unstaged diff；只有暂存区变更时，索引内容即磁盘内容
    const view: DiffView = change.has_unstaged_changes
      ? "unstaged"
      : change.has_staged_changes
        ? "staged"
        : "unstaged";

    let cancelled = false;
    getFileDiff(relPath.replace(/\\/g, "/"), view)
      .then((diff) => {
        if (!cancelled) setChangeMap(buildChangeMap(diff));
      })
      .catch(() => {
        // 取不到 diff 时保持无标注，不影响预览本身
      });

    return () => { cancelled = true; };
  }, [change, fileType, relPath]);

  // 点击变更行后的浮窗：点击外部或按 Esc 关闭
  useEffect(() => {
    if (!popover) return;

    const onMouseDown = (e: MouseEvent) => {
      if (popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setPopover(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setPopover(null);
    };

    document.addEventListener("mousedown", onMouseDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onMouseDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [popover]);

  useEffect(() => {
    let cancelled = false;

    async function load() {
      setLoading(true);
      setError(null);
      setContent(null);
      setImageUrl(null);
      setImageDimensions(null);
      setImageZoom("fit");
      setIsTruncated(false);

      if (objectUrlRef.current) {
        URL.revokeObjectURL(objectUrlRef.current);
        objectUrlRef.current = null;
      }

      try {
        const ext = getExtension(fullPath);

        let info;
        try {
          info = await stat(fullPath);
          if (cancelled) return;
          setFileSize(info.size || 0);
        } catch {
          if (cancelled) return;
        }

        const size = info?.size || 0;

        if (IMAGE_EXTENSIONS.has(ext)) {
          if (size > MAX_IMAGE_SIZE) {
            if (cancelled) return;
            setFileType("image");
            setError(t("filePreview.fileTooLarge", { size: formatSize(size), max: formatSize(MAX_IMAGE_SIZE) }));
            setLoading(false);
            return;
          }
          setFileType("image");
          const bytes = await readFile(fullPath);
          if (cancelled) return;
          const mimeType = ext === "svg" ? "image/svg+xml" : `image/${ext === "jpg" ? "jpeg" : ext}`;
          const blob = new Blob([bytes], { type: mimeType });
          const url = URL.createObjectURL(blob);
          objectUrlRef.current = url;
          setImageUrl(url);
        } else if (TEXT_EXTENSIONS.has(ext) || ext === "") {
          setFileType("text");
          const text = await readTextFile(fullPath);
          if (cancelled) return;
          if (text.length > MAX_TEXT_SIZE) {
            setContent(text.slice(0, MAX_TEXT_SIZE));
            setIsTruncated(true);
          } else {
            setContent(text);
          }
        } else {
          setFileType("binary");
        }
      } catch (e) {
        if (cancelled) return;
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (!cancelled) setLoading(false);
      }
    }

    load();
    return () => { cancelled = true; };
  }, [fullPath, t]);

  const highlightedLines = useMemo(
    () => (highlighted !== null ? splitHighlightedLines(highlighted) : []),
    [highlighted],
  );
  const hasChanges = changeMap.lineToBlock.size > 0;

  const canEdit = fileType === "text" && content !== null && !isTruncated;
  const isDirty = editing && content !== null && draft !== content;

  /** 有未保存修改时二次确认（返回 true 表示可以放弃） */
  const confirmDiscardEditing = (): boolean => {
    if (!isDirty) return true;
    return window.confirm(t("filePreview.discardChangesConfirm"));
  };

  /** 退出编辑时，如果本次编辑保存过，再通知父组件静默同步变更列表 */
  const notifyEditEndIfSaved = () => {
    if (!savedSinceEditRef.current) return;
    savedSinceEditRef.current = false;
    onEditEndRef.current?.();
  };

  const handleToggleEditing = () => {
    if (saving) return;
    if (editing) {
      if (!confirmDiscardEditing()) return;
      setEditing(false);
      setDraft("");
      setSaveError(null);
      notifyEditEndIfSaved();
    } else {
      if (!canEdit) return;
      setDraft(content ?? "");
      setSaveError(null);
      setPopover(null);
      savedSinceEditRef.current = false;
      setEditing(true);
    }
  };

  const handleCancelEditing = () => {
    if (!confirmDiscardEditing()) return;
    setEditing(false);
    setDraft("");
    setSaveError(null);
    notifyEditEndIfSaved();
  };

  const handleClosePreview = () => {
    if (!confirmDiscardEditing()) return;
    notifyEditEndIfSaved();
    onClose?.();
  };

  const handleSwitchToDiff = () => {
    if (!confirmDiscardEditing()) return;
    notifyEditEndIfSaved();
    onSwitchToDiff?.();
  };

  const handleSave = async () => {
    if (!editing || saving) return;
    // 内容没有变化时无需写盘
    if (content !== null && draft === content) return;

    setSaving(true);
    setSaveError(null);
    // 先通知父组件抑制文件监听器，再写盘，确保监听事件不会触发全局刷新
    onSaved?.();
    try {
      await writeFileContent(relPath.replace(/\\/g, "/"), draft);
      savedSinceEditRef.current = true;
      // 更新基准内容，但保持编辑模式，避免保存后编辑器滚动位置和光标跳动
      setContent(draft);
      setSavedFlash(true);
      if (savedFlashTimerRef.current !== null) {
        window.clearTimeout(savedFlashTimerRef.current);
      }
      savedFlashTimerRef.current = window.setTimeout(() => {
        setSavedFlash(false);
        savedFlashTimerRef.current = null;
      }, 2000);
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  /** 点击变更行：在鼠标位置弹出变更前/变更后对比浮窗 */
  const handleLineClick = (e: React.MouseEvent, blockIndex: number) => {
    const block = changeMap.blocks[blockIndex];
    if (!block) return;
    setPopover({ block, x: e.clientX, y: e.clientY });
  };

  const handleCopyPath = () => {
    navigator.clipboard?.writeText(relPath);
    setCopiedPath(true);
    setTimeout(() => setCopiedPath(false), 1500);
  };

  const handleCopyContent = () => {
    if (content === null) return;
    navigator.clipboard?.writeText(content);
    setCopiedContent(true);
    setTimeout(() => setCopiedContent(false), 1500);
  };

  if (loading) {
    return (
      <div className="empty-state">
        <div className="empty-state-icon-wrapper">
          <Loader2 size={32} className="spin" />
        </div>
        <div className="empty-state-text">{t("filePreview.readingFile")}</div>
        <div className="empty-state-sub">{relPath}</div>
      </div>
    );
  }

  if (error && fileType === "unknown") {
    return (
      <div className="file-preview-error">
        <div className="empty-state-icon-wrapper" style={{ color: "var(--error-color)" }}>
          <AlertTriangle size={28} strokeWidth={1.5} />
        </div>
        <div className="empty-state-text">{t("filePreview.cannotReadFile")}</div>
        <div style={{ fontSize: 12, color: "var(--error-color)", textAlign: "center", maxWidth: 500 }}>
          {error}
        </div>
        <div className="empty-state-sub" style={{ fontFamily: "var(--font-mono)", fontSize: 11, wordBreak: "break-all" }}>
          {fullPath}
        </div>
      </div>
    );
  }

  return (
    <div className="file-preview">
      {/* 统一单层文件头 */}
      <div className="file-preview-header">
        <div className="file-preview-header-path" title={relPath}>
          {fileType === "image" ? (
            <ImageIcon size={14} className="file-preview-type-icon" />
          ) : fileType === "text" ? (
            <FileText size={14} className="file-preview-type-icon" />
          ) : (
            <FileQuestion size={14} className="file-preview-type-icon" />
          )}
          <span className="file-preview-path-text">{relPath}</span>
          <button
            type="button"
            className="file-preview-copy-btn"
            onClick={handleCopyPath}
            title={copiedPath ? t("filePreview.copiedPath") : t("filePreview.copyRelativePath")}
          >
            {copiedPath ? <Check size={12} style={{ color: "var(--added-color)" }} /> : <Copy size={12} />}
          </button>
        </div>

        <div className="file-preview-header-meta">
          {onSwitchToDiff && (
            <button
              type="button"
              className="file-preview-switch-btn"
              onClick={handleSwitchToDiff}
              title={t("filePreview.switchToDiffTooltip")}
            >
              <Diff size={12} />
              <span>{t("filePreview.switchToDiff")}</span>
            </button>
          )}

          {highlightLang && fileType === "text" && (
            <span className="file-preview-meta-item">
              {highlightLang}
            </span>
          )}

          {fileType === "image" && imageDimensions && (
            <span className="file-preview-meta-item">
              {imageDimensions.w} × {imageDimensions.h} px
            </span>
          )}

          {fileType === "image" && (
            <button
              type="button"
              className={`file-preview-action ${imageZoom === "original" ? "active" : ""}`}
              onClick={() => setImageZoom((z) => (z === "fit" ? "original" : "fit"))}
              title={imageZoom === "fit" ? t("diff.fitTooltip") : t("diff.originalTooltip")}
            >
              {imageZoom === "fit" ? <Maximize2 size={13} /> : <Minimize2 size={13} />}
            </button>
          )}

          {fileSize > 0 && <span className="file-preview-meta-item">{formatSize(fileSize)}</span>}

          {hasChanges && (
            <span className="file-preview-meta-item file-preview-change-count" title={t("filePreview.linesChangedTooltip")}>
              {t("filePreview.linesChanged", { count: changeMap.lineToBlock.size })}
            </span>
          )}

          {isTruncated && <span className="file-preview-truncated-badge">{t("filePreview.truncated")}</span>}

          {savedFlash && (
            <span className="file-preview-meta-item" style={{ color: "var(--added-color)" }}>
              {t("filePreview.saved")}
            </span>
          )}

          {fileType === "text" && (
            <>
              <button
                type="button"
                className={`file-preview-edit-toggle ${editing ? "on" : ""} ${
                  ((!canEdit && !editing) || saving) ? "disabled" : ""
                }`}
                onClick={handleToggleEditing}
                aria-disabled={(!canEdit && !editing) || saving}
                title={
                  !canEdit && !editing
                    ? isTruncated
                      ? t("filePreview.editDisabledTruncated")
                      : t("filePreview.editDisabled")
                    : editing
                      ? t("filePreview.editOffTooltip")
                      : t("filePreview.editOnTooltip")
                }
                role="switch"
                aria-checked={editing}
                aria-label={t("filePreview.edit")}
              >
                <span className="file-preview-edit-toggle-track">
                  <span className="file-preview-edit-toggle-thumb" />
                </span>
                <span>{t("filePreview.edit")}</span>
              </button>
              <button
                type="button"
                className={`file-preview-action ${wrapLines ? "active" : ""}`}
                onClick={() => setWrapLines((w) => !w)}
                title={wrapLines ? t("filePreview.wrapLinesOff") : t("filePreview.wrapLinesOn")}
              >
                <WrapText size={13} />
              </button>
              {!editing && (
                <button
                  type="button"
                  className="file-preview-action"
                  onClick={handleCopyContent}
                  title={copiedContent ? t("filePreview.copiedAllCode") : t("filePreview.copyAllCode")}
                >
                  {copiedContent ? <Check size={13} style={{ color: "var(--added-color)" }} /> : <Copy size={13} />}
                </button>
              )}
            </>
          )}

          <div className="diff-open-with" ref={openMenuRef}>
            <button
              type="button"
              className={`diff-open-with-btn ${openMenuOpen ? "open" : ""}`}
              onClick={() => setOpenMenuOpen((v) => !v)}
              title={t("toolbar.chooseOpenMethod")}
            >
              <ExternalLink size={11} />
              <span>{t("diff.openWith")}</span>
              <ChevronDown size={11} />
            </button>
            {openMenuOpen && (
              <div className="diff-open-with-menu">
                {openMethods.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className="diff-open-with-item"
                    onClick={() => handleOpenWith(item.id)}
                  >
                    {item.label}
                  </button>
                ))}
              </div>
            )}
          </div>

          {onClose && (
            <button
              type="button"
              className="file-preview-close-btn"
              onClick={handleClosePreview}
              title={t("filePreview.closePreview")}
            >
              <X size={14} />
            </button>
          )}
        </div>
      </div>

      {/* 内容主体 */}
      <div className="file-preview-body">
        {error && fileType !== "unknown" && (
          <div className="file-preview-read-error">
            <AlertTriangle size={14} />
            <span>{error}</span>
          </div>
        )}

        {fileType === "text" && highlighted !== null && !editing && (
          <pre
            className={`file-preview-text file-preview-text-lines hljs ${wrapLines ? "wrap-lines" : ""}`}
            style={{ margin: 0, padding: 0 }}
            onScroll={() => setPopover(null)}
          >
            <code>
              {highlightedLines.map((lineHtml, i) => {
                const lineNo = i + 1;
                const blockIndex = changeMap.lineToBlock.get(lineNo);
                const isChanged = blockIndex !== undefined;
                const isModified = isChanged && changeMap.blocks[blockIndex].hasOld;
                const className = isChanged
                  ? `file-preview-line changed ${isModified ? "modified" : "added"}`
                  : "file-preview-line";
                return (
                  <div
                    key={lineNo}
                    className={className}
                    onClick={isChanged ? (e) => handleLineClick(e, blockIndex) : undefined}
                    title={isChanged ? t("filePreview.clickToCompareLines") : undefined}
                  >
                    <span className="file-preview-line-num">{lineNo}</span>
                    <span
                      className="file-preview-line-content"
                      dangerouslySetInnerHTML={{ __html: lineHtml || "\u200b" }}
                    />
                  </div>
                );
              })}
            </code>
          </pre>
        )}

        {fileType === "text" && editing && (
          <div className="file-preview-editor">
            <textarea
              className={`file-preview-editor-input ${wrapLines ? "wrap-lines" : ""}`}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
                  e.preventDefault();
                  handleSave();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  handleCancelEditing();
                }
              }}
              spellCheck={false}
              autoFocus
            />
            <div className="file-preview-editor-footer">
              <div className="file-preview-editor-status">
                {saveError ? (
                  <span className="file-preview-editor-error" title={saveError}>
                    <AlertTriangle size={13} />
                    <span>{t("filePreview.saveFailed")}: {saveError}</span>
                  </span>
                ) : isDirty ? (
                  <span className="file-preview-editor-dirty">
                    <span className="file-preview-editor-dot" />
                    {t("filePreview.unsavedChanges")}
                  </span>
                ) : (
                  <span className="file-preview-editor-hint">{t("filePreview.editorHint")}</span>
                )}
              </div>
              <div className="file-preview-editor-actions">
                <button
                  type="button"
                  className="file-preview-editor-btn"
                  onClick={handleCancelEditing}
                  disabled={saving}
                >
                  {t("common.cancel")}
                </button>
                <button
                  type="button"
                  className="file-preview-editor-btn primary"
                  onClick={handleSave}
                  disabled={saving || !isDirty}
                >
                  {saving ? <Loader2 size={13} className="spin" /> : <Save size={13} />}
                  <span>{saving ? t("filePreview.saving") : t("common.save")}</span>
                </button>
              </div>
            </div>
          </div>
        )}

        {fileType === "image" && imageUrl && (
          <div className={`file-preview-image-wrap ${imageZoom === "original" ? "original-size" : "fit-size"}`}>
            <img
              src={imageUrl}
              alt={relPath}
              className="file-preview-image"
              onLoad={(e) => {
                const img = e.currentTarget;
                setImageDimensions({ w: img.naturalWidth, h: img.naturalHeight });
              }}
            />
          </div>
        )}

        {fileType === "binary" && !error && (
          <div className="empty-state">
            <div className="empty-state-icon-wrapper">
              <FileQuestion size={28} strokeWidth={1.5} />
            </div>
            <div className="empty-state-text">{t("filePreview.binaryFile")}</div>
            <div className="empty-state-sub">
              {t("filePreview.binaryFileSub", { ext: getExtension(fullPath) || t("filePreview.noExtension") })}<br />
              {fileSize > 0 && formatSize(fileSize)}
            </div>
          </div>
        )}
      </div>

      {/* 变更行对比浮窗 */}
      {popover && (() => {
        const CARD_WIDTH = 460;
        const CARD_MAX_HEIGHT = 340;
        const GAP = 12;

        let left = popover.x + GAP;
        if (left + CARD_WIDTH > window.innerWidth - 8) left = popover.x - CARD_WIDTH - GAP;
        if (left < 8) left = 8;

        let top = popover.y + GAP;
        if (top + CARD_MAX_HEIGHT > window.innerHeight - 8) {
          top = Math.max(8, popover.y - CARD_MAX_HEIGHT - GAP);
        }

        return (
          <div className="file-preview-diff-popover" ref={popoverRef} style={{ left, top }}>
            <div className="file-preview-popover-header">
              <span>{t("filePreview.changeComparison")}</span>
              <button
                type="button"
                className="file-preview-popover-close"
                onClick={() => setPopover(null)}
                title={t("common.closeEsc")}
              >
                <X size={13} />
              </button>
            </div>
            <div className="file-preview-popover-body">
              {popover.block.oldLines.map((line) => (
                <div key={`old-${line.num}`} className="file-preview-popover-line removed">
                  <span className="file-preview-popover-num">{line.num}</span>
                  <span className="file-preview-popover-code">{line.text || "\u200b"}</span>
                </div>
              ))}
              {popover.block.newLines.map((line) => (
                <div key={`new-${line.num}`} className="file-preview-popover-line added">
                  <span className="file-preview-popover-num">{line.num}</span>
                  <span className="file-preview-popover-code">{line.text || "\u200b"}</span>
                </div>
              ))}
            </div>
          </div>
        );
      })()}
    </div>
  );
}
