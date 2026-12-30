/** One quoted CSV text cell. A leading = + - @ would run as a formula in a spreadsheet. */
export function csvCell(text: string): string {
  return `"${text.replace(/^[=+\-@]/, "'$&").replaceAll('"', '""')}"`
}
