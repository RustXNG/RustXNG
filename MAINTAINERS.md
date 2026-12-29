# Maintainers and access management

## Roster

| Account | Responsibility | Repository access |
| --- | --- | --- |
| [sahenjp](https://github.com/sahenjp) | Owner, organization settings, secrets, escalation | Admin |
| [RNA4219](https://github.com/RNA4219) | Maintainer — PR review, triage, merge & release operations | Maintain |
| [eightman999](https://github.com/eightman999) | Maintainer — PR review, triage, merge & release operations | Maintain |

All listed maintainers have equal authority in `.github/CODEOWNERS` and `.mergify.yml` to review, approve, merge,
pause (`merge:hold`), prioritize (`merge:fast`), and recover releases without waiting for the owner.
The organization team `@RustXNG/maintainers` is maintained alongside individual entries for future org-member onboarding.

Operational playbooks for day-to-day maintenance, CI triage, Dependabot, security baselines, and releases live in
[docs/MAINTAINING.md](docs/MAINTAINING.md) and [docs/RELEASING.md](docs/RELEASING.md).

[Apply to maintain an area](https://github.com/RustXNG/RustXNG/issues/new?template=maintainer_application.yml)
or contribute without access through a fork and PR. See [GOVERNANCE.md](GOVERNANCE.md).

## Autonomous maintainer scope vs owner scope

| Action | Maintainer (`maintain`) | Owner (`admin`) |
| --- | --- | --- |
| Triage Issues/PRs, manage labels, approve fork workflow runs | Yes | Yes |
| Review and approve contributor PRs (triggers Mergify auto-merge) | Yes | Yes |
| Pause or expedite merges (`merge:hold` / `merge:fast`) | Yes | Yes |
| Dispatch `Release`, `Release Automation`, `CI`, `Maintenance`, `Security Audit` | Yes | Yes |
| Publish RCs, hotfixes, and release retries; edit GitHub Releases | Yes | Yes |
| Update `.github/security-baseline.json` and handle Dependabot PRs | Yes | Yes |
| Rotate repository secrets (`CARGO_REGISTRY_TOKEN`, `RELEASE_PLEASE_TOKEN`) | Escalate to owner | Yes |
| Change branch protection, tag rulesets, org teams, collaborator permissions | Escalate to owner | Yes |

## Onboarding checklist for a new maintainer

1. Agree the area and responsibilities with the candidate; verify their **GitHub** account directly.
   Do not infer it from an external social display name.
2. Review their contributions and another person's changes together. Check that they can reproduce tests
   and identify limitations, not just produce a large number of commits.
3. Update this roster, `.github/CODEOWNERS`, and `.mergify.yml` in a reviewed PR.
4. Confirm version-tag protection, private vulnerability reporting, SHA pinning, and read-only default workflow tokens remain enabled.
5. Confirm the candidate is trusted with repository-wide write/maintain permissions, including Actions and release assets.
   If narrower trust fits better, keep the role as a public reviewer or grant Triage.
6. Send the collaborator or organization team invitation. Do not grant admin access as the default step.
7. After acceptance, verify the actual permission, share [docs/MAINTAINING.md](docs/MAINTAINING.md), and agree escalation coverage.

## Owner commands

These are operator examples, **not automatic onboarding**. Replace `GITHUB_LOGIN` only after explicit approval.
The repository is organization-owned; choose `triage`, `push` or `maintain` in the REST API to match the agreed work.

```bash
# Verify the account and current permission first.
gh api users/GITHUB_LOGIN --jq '{login, html_url}'
gh api repos/RustXNG/RustXNG/collaborators/GITHUB_LOGIN/permission

# Invite as an organization maintainer team member (preferred when joining the org).
gh api --method PUT orgs/RustXNG/teams/maintainers/memberships/GITHUB_LOGIN -f role=member

# Or grant repository collaborator access directly without org membership.
gh api --method PUT repos/RustXNG/RustXNG/collaborators/GITHUB_LOGIN -f permission=maintain

# Inspect pending invitations and verify accepted access.
gh api repos/RustXNG/RustXNG/invitations
gh api repos/RustXNG/RustXNG/collaborators/GITHUB_LOGIN/permission
```

When the team agrees to require peer approval on all PRs (including maintainer-authored PRs):

```bash
gh api --method PATCH repos/RustXNG/RustXNG/branches/main/protection/required_pull_request_reviews \
  -F required_approving_review_count=1
```

Cancel an unaccepted invitation through Settings -> Collaborators or the invitation API.
Remove accepted access only after an explicit owner decision:

```bash
gh api --method DELETE repos/RustXNG/RustXNG/collaborators/GITHUB_LOGIN
```

Never paste tokens into Issues, PRs, application forms, or shell command arguments.
GitHub authentication is handled by the operator's existing `gh` login.
