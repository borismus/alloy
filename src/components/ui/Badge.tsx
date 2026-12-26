import type { ReactNode } from 'react';
import styles from './Badge.module.css';

/** `local` is the solid green that marks a model running on-device, and `vm`
 * the solid accent that marks a VM thread; they are filled rather than tinted
 * so they stand out from the other tones. */
export type BadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'local' | 'vm';

export interface BadgeProps {
  tone?: BadgeTone;
  /** A glyph before the label, from ./icons (LockIcon, NoteIcon, SkillIcon, TaskIcon). */
  icon?: ReactNode;
  children: ReactNode;
  /** Hover hint for an abbreviated badge (e.g. the full model id). */
  title?: string;
}

/**
 * Small non-interactive status label: item type, model location, task state.
 * One shape and one size everywhere; tone carries the meaning. It never
 * wraps, so long labels truncate instead of growing a second line.
 */
export function Badge({ tone = 'neutral', icon, children, title }: BadgeProps) {
  return (
    <span className={`${styles.badge} ${styles[tone]}`} title={title}>
      {icon}
      {children}
    </span>
  );
}
