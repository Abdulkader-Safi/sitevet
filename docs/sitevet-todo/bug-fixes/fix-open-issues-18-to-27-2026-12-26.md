---
id: "fix-open-issues-18-to-27-2026-12-26"
status: "done"
priority: "high"
assignee: null
dueDate: null
created: "2026-12-26T19:56:34.000Z"
modified: "2026-12-26T20:05:00.000Z"
labels: ["bug", "rules"]
order: 1
---

# Fix open issues 18 to 27

- [x] #18 `render-blocking-scripts` skips `nomodule` scripts
- [x] #19 `img-dimensions` skips images positioned out of the flow inline
- [x] #20 `org-or-website` warns only on the start page
- [x] #21 duplicate checks compare only indexable pages
- [x] #22 `broken-external` reports 401, 403 and 429 as unscored info
- [x] #23 one noindex finding per page, and a fail only on the start page
- [x] #24 `external-rel` only counts links that open a new tab
- [x] #25 `inline-script-size` counts only scripts that run
- [x] #26 `contact-details` gives info when half the details are there
- [x] #27 `--media` hidden from the help, and its error says the feature is planned

## Done

Every fix has a test that failed before it. Decisions are in `PROGRESS.md`.
