import type { ComponentPropsWithoutRef } from "react";

type SelectProps = Omit<ComponentPropsWithoutRef<"select">, "multiple" | "size"> & {
  compact?: boolean;
};

export function Select({ compact = false, className = "", ...props }: SelectProps) {
  return (
    <div className="relative min-w-0">
      <select
        {...props}
        className={`peer block w-full appearance-none truncate forced-colors:appearance-auto forced-colors:pe-2 ${compact ? "ps-1.5 pe-6" : "ps-3 pe-9"} ${className}`}
      />
      <svg
        aria-hidden="true"
        className={`pointer-events-none absolute inset-y-0 my-auto text-gray-500 peer-disabled:opacity-50 dark:text-gray-400 forced-colors:hidden ${compact ? "end-1.5 size-3.5" : "end-3 size-4"}`}
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.75"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d="M3.5 5.75 8 10.25 12.5 5.75" />
      </svg>
    </div>
  );
}
