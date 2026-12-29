# Programs

Beyond the usual command-line tools, the box has Node, `just`, `difit` and a browser. For the browser, use the skill `use-browser`.

Run `codex exec` without `-s` or `--sandbox`. Codex's own sandbox cannot start in a box, so with these options every command fails. Without them, Codex can write everywhere, so let it review in a fresh clone outside `/workspace` and tell it to change nothing.

Gemini runs through Antigravity, as `agy --print`. Its `--mode auto` is not available in a box. It can write everywhere too, so the same applies to its reviews.

npm skips install scripts and versions younger than 7 days. Do not turn this off without asking the owner.
