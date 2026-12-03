// Pane name display helper (pure).

/**
 * A name split so a narrow header cuts the middle, not the end: "Claude Code 8" -> ["Claude Code", " 8"]
 * shows as "Claude C… 8". The tail is a last word with a digit ("8", "#12", "v2") or of one or two characters.
 */
export function nameParts(name: string): [string] | [string, string] {
  const m = /^(.*\S)(\s+(?:\S*\d\S*|\S{1,2}))$/.exec(name);
  return m && m[2].trim().length <= 6 ? [m[1], m[2]] : [name];
}
