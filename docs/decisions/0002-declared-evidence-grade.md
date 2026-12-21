# ADR 0002: Static evidence grades + separate runtime evidence

- Status: Accepted (amended, frozen after RFC 0001 approval)
- Date: 2026-12-20 (amended 2026-12-20)

## Context
The architecture plan proposed `Declared`. It also initially listed `Operational` as a grade in the same ordering. The approved RFC change separates runtime evidence from static grading.

## Decision
Adopt four static evidence grades, ordered weakest to strongest:
`Inferred < Structural < Declared < Verified`.

- `min_grade` filters apply only to static grades.
- Runtime relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`) are selected by explicit query option `runtime = Exclude | Include | Only` (default `Exclude`). Default queries never return them.
- A fact's effective static grade is the strongest static evidence on it. Runtime/operational evidence is tracked separately and never raises effective static grade.

Use `Declared` for facts stated by manifests, lockfiles, configuration, or explicit document references.

## Consequences
- Consumers can distinguish manifest-stated facts from guesses and from compiler proof.
- Runtime observations do not masquerade as static proof and are opt-in at query time.
- Grade ceilings/validation apply to static grades; runtime evidence is validated by runtime rules (e.g. `EXECUTED_AS` requires matching indexed Git revision + unique symbol).
