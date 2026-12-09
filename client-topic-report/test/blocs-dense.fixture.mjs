// Synthetic named choices only. No storage values or database writes.
export function denseFixture(fixture) {
  const doc = structuredClone(fixture);
  const patterns = fixture.drawing;
  const populationPerPattern = 600;
  doc.drawing = Array.from({ length: 1600 }, (_, i) => ({
    ...structuredClone(patterns[i % patterns.length]),
    index: i,
    position: [Math.cos(i * 2.4) * (1 + i % 100 / 100) + 2 * (i % 4 > 1), Math.sin(i * 2.4) * (1 + i % 100 / 100)],
  }));
  const population = patterns.length * populationPerPattern;
  for (const key of ['conversation_people', 'captured_people', 'analysis_people', 'grouped_people']) doc.counts[key] = population;
  doc.counts.drawn_people = doc.drawing.length;
  for (const statement of doc.statements) {
    const column = doc.drawing_statements.indexOf(statement.id);
    const counts = (rows) => {
      const result = { agree: 0, disagree: 0, pass: 0, missing: 0 };
      for (const person of rows) result[person.votes[column] ?? 'missing'] += populationPerPattern;
      return result;
    };
    statement.counts = counts(patterns);
    statement.groups = doc.groups.map((g) => [g.id, counts(patterns.filter((p) => p.group === g.id))]);
  }
  doc.counts.latest_pairs = doc.statements.reduce((n, s) => n + s.counts.agree + s.counts.disagree + s.counts.pass, 0);
  for (const [index, set] of doc.sets.entries()) {
    const counts = (rows) => {
      const result = { consistent_for: 0, consistent_against: 0, mixed: 0, too_few: 0 };
      for (const person of rows) result[person.classes[index]] += populationPerPattern;
      return result;
    };
    set.counts = counts(patterns);
    for (const key of ['consistent_for', 'consistent_against', 'mixed', 'too_few']) set.expected[key] *= 8;
    for (const group of set.groups) {
      const members = patterns.filter((p) => p.group === group.group);
      group.people = members.length * populationPerPattern;
      group.counts = counts(members);
      for (const key of ['consistent_for', 'consistent_against', 'mixed', 'too_few']) group.expected[key] *= 8;
    }
    set.across_groups = { larger_side: 'consistent_for', shares: [[0, 0.5], [1, 0]], smallest_to_largest: 0, supported: false };
  }
  return doc;
}
