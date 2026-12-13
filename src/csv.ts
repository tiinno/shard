// RFC 4180 CSV. NULL becomes an empty field; an empty string becomes "" so the two stay distinct.
const field = (v: string | null) => (v === null ? "" : v === "" || /[",\r\n]|^\s|\s$/.test(v) ? `"${v.replace(/"/g, '""')}"` : v);

export function toCsv(header: string[], rows: (string | null)[][]): string {
  return [header, ...rows].map((r) => r.map(field).join(",")).join("\r\n") + "\r\n";
}
