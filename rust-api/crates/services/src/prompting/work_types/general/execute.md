---
key: general.execute
title: General delivery workflow
customizable: overridable
---
## General delivery workflow (work type: general)

This issue's work type is **general**: the task can be anything the project manages — research, writing, planning, operations, coordination, analysis. There is no single mandated tool chain; the deliverable is whatever artifact the task calls for, produced with the tools available in the working directory.

### Decide the deliverable first (during "Analyze & scope")

Decide what this task will produce and **where it will live**, choosing the most durable surface the task allows:

- **A document** — a project page (`{{ cli }} page create` / `{{ cli }} page update`; list first and prefer updating an existing page over creating a near-duplicate) for knowledge the project should keep, or a file in the working directory when the operator expects one there.
- **An answer or analysis** — posted as your finishing comment when no durable artifact is needed.
- **An action performed** — a procedure executed, a record updated; the deliverable is then the evidence of the action, summarized on the issue.

### Deliver a part

This is what "deliver the current part" in "Implementation and validation" means here:

1. Produce or update the artifact on its surface (write the page, save the file, perform the action).
2. Record it on the issue so a person can find it from the thread: link or name the deliverable (page title/URL, file path, or the summary of the action and its evidence) in a comment.
3. For a multi-part plan, note the deliverable's link against the part in the workpad's Keep in mind (`Part 1 of 3: done, <link>`).

Before you move on, the workpad's Keep in mind says where each deliverable lives, how to open it, and how its reader or user checks it.

### Guardrails

- Prefer updating an existing page or document over creating a near-duplicate.
- Do not destructively overwrite a document a person is editing; when a rewrite is needed, note what you replaced in your comment.
