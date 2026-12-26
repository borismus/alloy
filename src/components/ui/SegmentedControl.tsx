import { ToggleButton, ToggleButtonGroup } from 'react-aria-components';
import styles from './SegmentedControl.module.css';

export interface SegmentOption {
  id: string;
  label: string;
  /** Marks one option with a dot, as the model picker marks a default effort. */
  marked?: boolean;
}

export interface SegmentedControlProps {
  'aria-label': string;
  options: SegmentOption[];
  value: string;
  onChange: (value: string) => void;
}

/**
 * Single-select segmented control, built on React Aria's ToggleButtonGroup
 * (roving focus, arrow-key navigation, single selection). Used for the sidebar
 * type filter and the Settings appearance control.
 */
export function SegmentedControl({ options, value, onChange, ...props }: SegmentedControlProps) {
  return (
    <ToggleButtonGroup
      {...props}
      className={styles.group}
      selectionMode="single"
      disallowEmptySelection
      selectedKeys={new Set([value])}
      onSelectionChange={(keys) => {
        const key = [...keys][0];
        if (key != null) onChange(String(key));
      }}
    >
      {options.map((option) => (
        <ToggleButton
          key={option.id}
          id={option.id}
          className={styles.segment}
          aria-label={option.marked ? `${option.label} (default)` : undefined}
        >
          {option.label}
          {option.marked && <span className={styles.mark} aria-hidden="true" />}
        </ToggleButton>
      ))}
    </ToggleButtonGroup>
  );
}
