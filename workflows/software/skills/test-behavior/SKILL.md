---
name: test-behavior
description: Choose behavioral examples for owner review and plan focused verification of features, bug fixes or refactors. Use before the combined design review for substantial changes and when the verification strategy changes.
---

# Test behavior

## What needs a decision?

Find the smallest example where two reasonable implementations disagree. Show the input, action and observable outcome. Prefer a short named test the owner can read beside the sketch. Leave irrelevant data and setup in helpers. Split examples that force the reader to track unrelated decisions.

Separate an accepted rule from a proposed interpretation. A passing test can encode the wrong rule. If the intended result is unclear, surface the choice before treating it as a guarantee. When a rule changes, identify which old expectations it supersedes.

## What can the agent verify?

For each important risk, identify a plausible wrong result and the evidence that would catch it. Use the cheapest level that exercises the relevant boundary.

- Test isolated logic with examples, boundaries and invariants. Suggest a simple independent reference model and generated sequences when operations interact heavily.
- For storage and concurrency, exercise the real boundary with controlled failures, interrupted operations or explicitly ordered responses. Prefer deterministic coordination over sleeps.
- For user journeys, exercise the actual controls or CLI. Calling the underlying method alone misses wiring errors. Use a representative workload or real device for claims that depend on scale or hardware.

Prefer tests first for complex behavior. For a bug, reproduce the failure before fixing it when practical. A compile error or stub panic gives limited evidence. Confirm the final test detects the intended failure. Keep useful regressions. Avoid duplicate permutations and assertions tied to private implementation details.

Before refactoring, establish the behavior to preserve. Before optimizing, measure a representative baseline and compare under the same conditions. Rerun the affected checks after edits and the project's standard checks before delivery. Investigate failures. Never weaken or skip expectations just to get a pass.

Use coverage to investigate untested risks. Skip routine mutation campaigns and percentage targets. Report material gaps, including anything simulated or untested. Ask the owner only about product choices.
