// How data volume looks on a belt.

export interface Flow {
  /** 0 is a belt that carries nothing. 1 to 4 are ever faster belts. */
  tier: 0 | 1 | 2 | 3 | 4;
  /** Units per second. */
  speed: number;
  /** Distance between two items. */
  spacing: number;
  /** Of every `cycle` places on the belt, `filled` carry an item. */
  cycle: number;
  filled: number;
}

export const TIERS = [
  { label: "under 1,000 rows", limit: 1e3, speed: 1.1 },
  { label: "under 100,000 rows", limit: 1e5, speed: 1.7 },
  { label: "under 10 million rows", limit: 1e7, speed: 2.4 },
  { label: "10 million rows or more", limit: Infinity, speed: 3.2 },
] as const;

export function flowOf(rows: number | null): Flow {
  const index = TIERS.findIndex((t) => (rows ?? 0) < t.limit);
  const tier = (index + 1) as 1 | 2 | 3 | 4;
  const speed = TIERS[index]!.speed;
  // From 2.2 apart for a handful of rows to 0.62 for a hundred million.
  const fill = Math.min(1, Math.log10(Math.max(1, rows ?? 0)) / 8);
  const spacing = 2.2 - fill * 1.58;
  // A table with three rows sends three items past, then a gap.
  const few = rows !== null && rows < 10;
  return { tier, speed, spacing, cycle: few ? 14 : 1, filled: few ? rows : 1 };
}

export function count(n: number): string {
  return n.toLocaleString("en-US");
}

export function rowsText(n: number): string {
  return n === 1 ? "1 row" : `${count(n)} rows`;
}
