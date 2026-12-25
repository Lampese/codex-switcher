import { t } from "../i18n";
export function BetaBadge() {
  return (
    <span className="rounded border border-blue-200 bg-blue-50 px-1.5 py-0.5 text-[10px] font-medium leading-none text-blue-700 dark:border-blue-800 dark:bg-blue-900/30 dark:text-blue-300">
      {t("Beta")}
    </span>
  );
}
