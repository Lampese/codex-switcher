// Replace placeholders in the message only, never inside account names or diagnostics.
export function formatMessage(
  source: string,
  values: readonly (string | number)[],
  catalog?: Readonly<Record<string, string>>,
): string {
  const message = catalog && Object.prototype.hasOwnProperty.call(catalog, source)
    ? catalog[source] || source
    : source;
  if (!values.length) return message;
  return message.replace(/\{(\d+)\}/g, (match, index) => String(values[Number(index)] ?? match));
}
