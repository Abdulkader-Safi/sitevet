---
id: "webmcp-tools-in-chrome-2026-12-28"
status: "done"
priority: "high"
assignee: null
dueDate: null
created: "2026-12-28T11:31:21.000Z"
modified: "2026-12-28T11:37:02.000Z"
labels: ["feature", "library", "agentic-browsing"]
order: 2
---

# Agentic browsing: WebMCP tools in Chrome

- [x] Start Chrome with `--enable-features=WebMCP`
- [x] List the tools a page registers, from forms and from scripts
- [x] Warn above 40 tools on a page
- [x] With a Chrome that has no WebMCP, the checklist says script tools were not looked for

## Done

Tested in Chrome 159 with one form tool and one script tool. Decisions are in `PROGRESS.md`.
