import { useMemo } from "react";

interface Props {
  repoName: string;
  /** 用于稳定选色的唯一键（如仓库路径）；未传时回退为 repoName */
  colorKey?: string;
  /** 同一首字母分组内的编号（从 0 开始）；不传或为 null 时不显示数字 */
  index?: number | null;
  size?: number;
}

// 亮/暗主题下均与白色文字保持高对比度的调色板，基于唯一键稳定哈希选色
const PALETTE = [
  "#DC2626", "#DB2777", "#9333EA", "#7C3AED", "#4F46E5",
  "#2563EB", "#0284C7", "#0891B2", "#0D9488", "#059669",
  "#4D7C0F", "#B45309", "#C2410C", "#E11D48", "#6D4C41",
  "#475569",
];

/** 基于字符串的稳定哈希 → 0..PALETTE.length-1 */
function hashColor(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i++) {
    h = (h * 31 + s.charCodeAt(i)) >>> 0;
  }
  return h % PALETTE.length;
}

export default function RepoAvatar({ repoName, colorKey, index = null, size = 18 }: Props) {
  const { letter, color } = useMemo(() => {
    const letter = (repoName.trim()[0] || "?").toUpperCase();
    const color = PALETTE[hashColor(colorKey ?? repoName)];
    return { letter, color };
  }, [repoName, colorKey]);

  // 字号：根据尺寸自适应（保持单字母完美居中显示）
  const fontSize = Math.max(9, Math.floor(size * 0.48));
  const radius = Math.max(3, Math.floor(size * 0.25));

  return (
    <div
      className="repo-avatar"
      style={{
        width: size,
        height: size,
        backgroundColor: color,
        borderRadius: radius,
        fontSize,
        flexShrink: 0,
      }}
      title={repoName}
    >
      <span className="repo-avatar-letter">{letter}</span>
      {index !== null && <span className="repo-avatar-num">{index}</span>}
    </div>
  );
}
