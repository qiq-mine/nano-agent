import type { SVGProps } from 'react';

interface SpikeMarkProps extends SVGProps<SVGSVGElement> {
  size?: number;
}

/**
 * 4-spoke radial editorial glyph anchored to docs/design.md.
 */
export function SpikeMark({ size = 20, className, ...props }: SpikeMarkProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      className={className}
      {...props}
    >
      <path
        d="M12 2.5V21.5M2.5 12H21.5M5.28 5.28L18.72 18.72M18.72 5.28L5.28 18.72"
        stroke="currentColor"
        strokeWidth="2.1"
        strokeLinecap="round"
      />
    </svg>
  );
}
