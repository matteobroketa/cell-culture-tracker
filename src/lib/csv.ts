// Spreadsheet programs run a cell as a formula when it starts with one of
// these characters, so exported text that begins with them is prefixed with an
// apostrophe. See OWASP "CSV Injection".
const FORMULA_TRIGGER = /^[=+\-@\t\r]/;

export function neutralizeFormula(text: string): string {
  return FORMULA_TRIGGER.test(text) ? `'${text}` : text;
}

// Only strings are neutralised: numbers are written as numbers, so a negative
// value such as -4.5 stays numeric.
export function escapeCsv(value: unknown): string {
  if (value === null || value === undefined) {
    return "";
  }
  const str = typeof value === "string" ? neutralizeFormula(value) : String(value);
  if (/[",\n\r]/.test(str)) {
    return `"${str.replace(/"/g, "\"\"")}"`;
  }
  return str;
}

export function toCsv(headers: string[], rows: unknown[][]): string {
  const lines: string[] = [];
  lines.push(headers.map((h) => escapeCsv(h)).join(","));
  for (const row of rows) {
    lines.push(row.map((v) => escapeCsv(v)).join(","));
  }
  return `${lines.join("\n")}\n`;
}
