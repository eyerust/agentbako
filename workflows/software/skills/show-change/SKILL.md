---
name: show-change
description: Show the owner a change in difit, with a reading order and numbered notes, and read their comments. Use whenever the owner should review source, and when they say that they have reviewed it.
---

# Show a change

The owner reads the change in their browser and comments on lines. Guide them, so that a light read is enough to understand it.

## Prepare

- Commit first and show commits, so that what was reviewed has an ID. The first review covers the whole change from its base. A follow-up covers only what changed since the last review. Say which one it is.
- Order the files in a file outside the project, one pattern per line: definitions before the code that uses them, then tests, then the rest.
- Write a few numbered notes at the places that matter, in reading order: what to look at, why it is so, and what you decided yourself. Do not describe what the code already says.

## Start

```bash
GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=diff.orderFile GIT_CONFIG_VALUE_0=/path/to/order \
  difit CANDIDATE BASE --host 127.0.0.1 --port 4966 --background --keep-alive --clean --comment "$(cat notes.json)"
```

`notes.json` holds a list. `side` is `new`, or `old` for deleted lines:

```json
[{ "type": "thread", "filePath": "src/a.rs", "position": { "side": "new", "line": 12 }, "body": "1 · Start here. …" }]
```

- Without `--keep-alive`, difit ends when the owner closes the tab.
- `--clean` also deletes the comments of an earlier review, so read those first.
- If the port is taken, difit silently chooses another. It prints the one it got. Stop the old review and start again.
- Check that the page answers and lists the expected files. Then send the review link and ask the owner to close older difit tabs.

## Read the comments

When the owner says that they are done, run `difit comment get --port 4966`. It also returns your own notes. If there are no comments from the owner, say so and ask, since they may have been lost.

Answer or carry out every comment, and list in the chat what you did with each. A comment that asks a question gets an answer, not a change. Stop difit once the change is accepted.
