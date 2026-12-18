"""Report scheduled failures and optional aggregate engine health."""
import json
import os
import re
import subprocess
from datetime import datetime, timedelta, timezone
from urllib.request import urlopen


def api(path, *args):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/{path}", *args]))


STALE_AFTER = timedelta(days=3)


def is_stale(runs, now):
    return not runs or now - datetime.fromisoformat(runs[0]["created_at"]) > STALE_AFTER


def scheduled_state(runs):
    results = [r["conclusion"] for r in runs[:2]]
    if results[:1] == ["success"]:
        return False
    if results == ["failure", "failure"]:
        return True
    return None


def engine_state(data):
    gauges = {}
    for key, engine, value in re.findall(
        r'^searxng_engines_(\w+)\{engine="([^"]+)"\} ([\d.]+)$', data, re.M
    ):
        gauges.setdefault(engine, {})[key] = float(value)
    if not gauges:
        raise ValueError("Missing engine metrics")
    failing = slow = 0
    for g in gauges.values():
        failing += g["consecutive_failures"] >= 3 or g["suspended_seconds"] > 0
        count = g["request_count_total"]
        slow += count >= 100 and g["response_time_total_seconds"] / count > 5
    return failing, slow


def reconcile(issues, key, failed, detail):
    marker = f"<!-- rustxng-maintenance:{key} -->"
    current = next((i for i in issues if i["user"]["login"] == "github-actions[bot]"
                    and "pull_request" not in i and (i["body"] or "").startswith(marker)), None)
    if failed and not current:
        api("issues", "-f", f"title=[maintenance] {key}", "-f", f"body={marker}\n{detail}")
    elif failed is False and current:
        api(f"issues/{current['number']}", "-X", "PATCH", "-f", "state=closed")


def main():
    issues = [item for page in api("issues?state=open&per_page=100", "--paginate", "--slurp") for item in page]
    report = ["## RustXNG 運用状況"]
    for workflow in ("nightly-bench", "security"):
        runs = api(f"actions/workflows/{workflow}.yml/runs?branch=main&event=schedule&status=completed&per_page=2")["workflow_runs"]
        state = scheduled_state(runs)
        if runs:
            link = runs[0]["html_url"]
            reconcile(issues, workflow, state, f"Two consecutive scheduled failures. [Latest run]({link})")
            report.append(f"- [{workflow}]({link}) — {runs[0]['conclusion']}")
        stale = is_stale(runs, datetime.now(timezone.utc))
        reconcile(issues, f"{workflow} schedule", stale, "No completed scheduled run in the last 3 days. Check that the workflow and its schedule are enabled.")
        if stale:
            report.append(f"- {workflow} の定期実行が 3 日以上ありません")
    url = os.getenv("METRICS_URL")
    if url:
        try:
            if not url.startswith("https://"):
                raise ValueError
            with urlopen(url, timeout=15) as response:
                failing, slow = engine_state(response.read(4_000_000).decode())
        except Exception:
            reconcile(issues, "metrics unavailable", True, "Check the configured metrics endpoint.")
            report.append("- メトリクス取得失敗")
        else:
            reconcile(issues, "metrics unavailable", False, "")
            reconcile(issues, "engine health", failing > 0, "An engine is suspended or has failed at least three times. Inspect /stats/errors.")
            reconcile(issues, "engine latency", slow > 0, "Mean upstream latency exceeds 5 seconds over at least 100 requests.")
            report.append(f"- エンジン異常 {failing} 件、遅延 {slow} 件")
    else:
        report.append("- インスタンス監視は未設定")
    if datetime.now(timezone.utc).weekday() == 6 or os.getenv("GITHUB_EVENT_NAME") == "workflow_dispatch":
        report.append("### 週次確認 — 未解決の項目（最新100件まで）")
        for item in issues[:100]:
            kind = "PR" if "pull_request" in item else "Issue"
            report.append(f"- [{kind} #{item['number']}]({item['html_url']})")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as output:
        print("\n".join(report), file=output)


if __name__ == "__main__":
    main()
