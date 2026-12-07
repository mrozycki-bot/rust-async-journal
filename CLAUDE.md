# async-journal

Async Rust library for reading the systemd journal through libsystemd. [DESIGN.md](DESIGN.md) is the design; [PLAN.md](PLAN.md) is the implementation plan, in phases with exit criteria.

## Code quality standards

@CONTRIBUTING.md

## Working rules

- Implement the plan's phases in order. A phase is done only when its exit criterion is met and, from phase 1 on (phase 0 has no crate), `just test` passes on every image. Report the real result, including failures.
- Never disable, skip, remove or weaken a failing test without the user's explicit permission in chat (CONTRIBUTING.md section 5 lists what counts). Report the failure and its cause, and ask.
- Never write `unsafe` in the library outside `src/sys/` without asking the user first.
- Every `#[allow(...)]` gets a comment directly above it explaining why the lint cannot be satisfied.
- Run automated checks through `just` recipes; add new checks as recipes, never as standalone shell scripts.
- When a check in `verification/` or a test shows libsystemd behaving differently than DESIGN.md says, report it to the user before changing the design or the test.
