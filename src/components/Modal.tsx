import { type ReactNode, useLayoutEffect, useRef } from "react";

type Props = {
  labelledBy: string;
  describedBy?: string;
  onCancel?: () => void;
  children: ReactNode;
};

// Keep keyboard focus and Escape in the active dialog, including in WebKit.
// The body of each dialog can scroll independently of its action buttons.
export function Modal({ labelledBy, describedBy, onCancel, children }: Props) {
  const ref = useRef<HTMLDialogElement>(null);

  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);

  return (
    <dialog
      ref={ref}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      onCancel={(event) => {
        event.preventDefault();
        onCancel?.();
      }}
      className="m-auto w-[calc(100%-2rem)] max-w-md overflow-hidden rounded-2xl bg-white text-gray-900 shadow-xl backdrop:bg-black/45 dark:bg-gray-900 dark:text-gray-100"
    >
      {children}
    </dialog>
  );
}
