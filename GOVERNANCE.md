# Governance and maintainer participation

RustXNG is an open-source project based on SearXNG, licensed AGPL-3.0-or-later.
Participation is open; repository access is granted explicitly, not by popularity, payment, or automated scoring.

## Current responsibility

- Repository owner: [@sahenjp](https://github.com/sahenjp) (organization settings, secrets, final escalation).
- Maintainers: [@RNA4219](https://github.com/RNA4219) and [@eightman999](https://github.com/eightman999), alongside [@sahenjp](https://github.com/sahenjp) (see [MAINTAINERS.md](MAINTAINERS.md)).
- Day-to-day triage, PR review, merging, Dependabot upkeep, and release recovery are shared across all maintainers so no single person is a bottleneck. See [docs/MAINTAINING.md](docs/MAINTAINING.md).
- AI tools may assist development and review. The person submitting or merging a change remains responsible
  for understanding it, checking the diff, reproducing relevant tests, and disclosing material limitations.

## Ways to participate

| Role in the project | Work | GitHub access |
| --- | --- | --- |
| Contributor | Reports, documentation, fixtures, benchmarks, code | Forks and PRs; no invitation required |
| Reviewer | Reproduce reports, inspect diffs, suggest tests and priorities | Public reviews; no write access required |
| Maintainer | Sustain areas, review and merge changes, triage work, run releases | Explicit `maintain` access (or `@RustXNG/maintainers` team) |
| Owner | Access management, org/repo policy, secrets rotation, sensitive escalation | Owner/admin; not granted through the application form |

These project roles are not a promise of equivalent GitHub permission names.
The repository belongs to the RustXNG organization, so Triage, Write and Maintain roles are available.
Grant the narrowest role that fits the agreed work.
See [GitHub's organization repository roles](https://docs.github.com/en/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/repository-roles-for-an-organization).

## Apply to maintain an area

Use the [maintainer application form](https://github.com/RustXNG/RustXNG/issues/new?template=maintainer_application.yml).
Include your GitHub account, proposed area, relevant contributions or experience, review interests,
and realistic availability. Experience from other projects counts; commit counts are not a ranking system.
Do not put private contact information, credentials, or employment information in a public application.

Maintainers discuss the scope publicly where possible. A typical path is a small PR,
a review of another contribution, and an agreed period of shared work before access is considered.
There is no promised response deadline or automatic promotion. Applications can be deferred or declined with a reason.
An invitation is sent only after explicit selection and agreed responsibilities.

## Review and merge

- One coherent purpose per PR; large behavior or architecture changes start with an Issue.
- Maintainers first reproduce or understand the issue, then evaluate correctness, compatibility, resource use,
  security, and the evidence. CI passing alone is not proof of correctness.
- Use squash merge via Mergify (`CI Gate` green against current `main`, all review threads resolved).
- Any listed maintainer can approve an external contributor's PR to enqueue it for automatic squash merge.
- For substantive changes by a maintainer, request review from another maintainer when practical; use `merge:hold` whenever a PR needs explicit peer sign-off before queuing.
- The owner retains an emergency branch-protection bypass (`enforce_admins=false`) strictly for recovery, not routine merging with failing checks;
  any use should be documented with the reason and follow-up verification.
- Sensitive dependency, authentication, network-fetching, workflow, and release changes warrant careful peer review.

## Releases and access

Version tags matching `v*` cannot be updated or deleted under the active ruleset.
Routine releases are fully automated via [Release Automation](.github/workflows/release-please.yml), Mergify, and [Release](.github/workflows/release.yml) once `CI Gate` passes on the release PR and `main`. Any maintainer can pause a pending release by adding the `merge:hold` label to the Release Please PR, or dispatch dry runs, RCs, and retries manually. See [docs/RELEASING.md](docs/RELEASING.md).

Use a new release tag rather than replacing published binaries.
A write/maintain collaborator can affect Actions and release assets; tag rules do not protect every existing asset.
Use the Triage role, not write access, for someone trusted only to triage Issues or review one narrow area.
Access is reviewed when responsibilities change; invitations can be cancelled and access revoked by the owner.
Inactive maintainers can step back without losing attribution for past work.

## Decisions and escalation

Use Issues for reproducible bugs and scoped proposals; use Discussions for usage questions and exploratory ideas.
Record the decision, trade-offs, and evidence on the relevant work item. If agreement is not reached,
the owner makes the final project decision and explains it.
See [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) for conduct and [SECURITY.md](SECURITY.md) for private vulnerability reporting.
