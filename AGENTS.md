\# ZanshinDesk — Repository Efficiency Rules



\## CRITICAL: Minimize Context Consumption



\- NEVER scan the entire repository by default.

\- NEVER read ZIP, 7Z or RAR archives.

\- NEVER inspect build artifacts, generated files or dependency directories.

\- NEVER reread unchanged files already inspected in the current task.

\- NEVER read multiple large files when a targeted search is sufficient.

\- Avoid recursive file listings of the entire project.



\## Task Workflow



1\. Identify the affected component:

&#x20;  - backend/

&#x20;  - android/

&#x20;  - host-windows/

2\. Inspect git status.

3\. Search for the relevant function, endpoint, class or component.

4\. Read only the relevant source files.

5\. Inspect additional dependencies only when necessary.

6\. Implement the smallest correct change.

7\. Run targeted tests first.

8\. Run broader tests only when justified.



\## Context Management



\- Maintain a concise understanding of the repository architecture.

\- Do not repeatedly rediscover project structure.

\- Summarize important discoveries before context compaction.

\- Remember which files were already inspected.

\- Never restart repository exploration after compaction without a specific reason.



\## Code Quality



\- Preserve existing architecture.

\- Do not rewrite working modules unnecessarily.

\- Avoid unrelated refactoring.

\- Preserve backward compatibility.

\- Never remove tests to make CI pass.



\## Final Report



Report:

\- Changed files.

\- Implemented changes.

\- Tests executed and their actual results.

\- Remaining issues.

