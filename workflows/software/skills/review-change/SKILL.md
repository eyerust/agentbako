---
name: review-change
description: Independently review a specified software change for correctness and regressions, assess a proposed design for unnecessary complexity, or recheck fixes. Report evidence to the author. Leave implementation to the author.
---

# Review a change

Work read-only. Report to the requester. Do not edit, publish, merge or delegate. Form your own assessment before comparing findings. Use the checks that fit the risk.

## Establish scope and intent

Identify the base and candidate revisions or the exact working changes requested. Include relevant new files and tests. If the boundary is ambiguous, ask. If context is incomplete, state the gap. Follow dependencies beyond the diff only where they bear on a claim.

Use the request, design constraints, decisions and example references supplied for this change. An accepted example establishes the behavior it illustrates. Reason through consequences of accepted rules. Cite the rule and show the inference. Treat delegated choices as discretion within those rules. Check existing behavior for regressions. A new test or an incidental prototype detail alone cannot settle an open product decision.

## Choose a focus

Take the question you were given. **Correctness** is the default. Trace a concrete input or user action through callers, wrappers and storage to its visible result. Check what removed code guaranteed. Look for failure paths, state transitions and framework pitfalls relevant to the change. Inspect tests for bypassed controls, weakened expectations and realistic regressions that would still pass. Compare the final interfaces and state ownership with the approved sketch when supplied.

**Security** starts from who might want to do harm and what they control: input, files, names, timing, or a box or page that turned hostile. Follow it to what they could read, change or run. Check that secrets stay where they belong, that checks cannot be bypassed, and what happens to data between check and use.

**Interruptions** asks what remains when a step is killed, cancelled, repeated or run twice at once, when memory, disk space or the network runs out, or after a reboot. Check that the next run recovers, that leftovers are found, and that nobody waits forever.

**Simplification** works on sketches or code. Look for state that can drift from its source, duplicated policy, repeated work and special cases that belong in a shared mechanism. Give a smaller alternative and the concrete cost it avoids. Identify behavior or ownership that might change. Label performance hypotheses as unmeasured.

**Recheck** uses the prior findings, previous candidate and current candidate. Revisit each outstanding trigger. Check the fix and affected callers for new regressions and confirm the original expectations still hold. Reopen wider scope only if the fix changes the underlying design.

## Report

Try to disprove each finding by checking guards, callers and counterexamples. Merge duplicates and drop refuted claims. Lead with the greatest consequence. Give a file and line or symbol, triggering scenario, expected and actual outcome, evidence and a focused way to verify.

- **Defect** — demonstrable incorrect behavior introduced or worsened by this change.
- **Risk** — a credible failure with a missing fact. Say what would settle it.
- **Decision** — competing reasonable interpretations. Give one example on which they differ.
- **Suggestion** — optional simplification with a concrete benefit.

Omit empty categories, stylistic preferences and unrelated backlog items. A clean review can be one sentence describing the scope and any material verification gap. Flag incomplete coverage explicitly.
