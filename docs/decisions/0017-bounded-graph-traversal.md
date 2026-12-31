# ADR 0017: Bounded graph traversal

- Status: Accepted (2026-12-30), on the condition that an incomplete result always says
  so. ADR 0018 sets the default grade.
- Date: 2026-12-30
- Amended by: ADR 0022 (Phase 5)

## Context
The architecture asks for a recursive query with depth, fan-out and time limits. In a
single recursive SQL query, PostgreSQL cannot remember nodes across branches, so
cycles are walked again and a limit on the number of nodes cannot be applied early.

## Decision
- `GraphStore::traverse` walks breadth first and sends one query per level. All levels
  read the same snapshot.
- A request sets direction, kinds, minimum grade, runtime mode and limits. The minimum
  grade applies to static relationships only (RFC 0001 §6).
- Limits, with default and maximum: depth 3 / 16, relationships per entity 50 / 1,000,
  entities 500 / 10,000, time 2 s / 30 s. Higher values are lowered to the maximum.
- When an entity has too many relationships, the best graded are kept.
- `limits_hit` names each limit that left something out, and `truncated()` is true if
  there is any. Running out of time returns what was found so far.
- Only entities that exist at the requested revision are visited.

## Consequences
- Latency grows with depth by one round trip per level. Measurements are in the
  Phase 3 report.
- A large commit refreshes PostgreSQL's planner statistics. Without them, traversal
  right after indexing scanned the whole project and could reach its time limit.
- No adjacency cache or graph database is needed at the measured size.
