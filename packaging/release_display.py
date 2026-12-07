"""Project adapter for ship-release's four views of the already published notes."""
from pathlib import Path
import re

import release_flow as flow


START = "<!-- ship-release:latest -->"
END = "<!-- /ship-release:latest -->"


def render(readme, changelog, release):
    version = release["version"]
    notes = release["notes"]
    flow.version(version)
    flow.require(START not in notes and END not in notes and notes.startswith(f"工作台 {version}\n"),
                 "签名说明与展示版本不一致或包含管理标记")
    latest = f"{START}\n## 最新版 {version}\n\n{notes}\n{END}"
    entry = f"## [{version}]\n\n{notes}\n"
    def newline(text):
        if text and "\r\n" in text:
            flow.require("\n" not in text.replace("\r\n", ""), "展示文档换行格式混用，需先整理")
            return "\r\n"
        return "\n"
    readme_eol, changelog_eol = newline(readme), newline(changelog)
    readme = readme.replace("\r\n", "\n")
    changelog = changelog.replace("\r\n", "\n") if changelog else "# 更新日志\n"
    if START in readme or END in readme:
        flow.require(readme.count(START) == readme.count(END) == 1 and readme.index(START) < readme.index(END),
                     "README 的最新版区有多个或不完整的管理标记")
        i, j = readme.index(START), readme.index(END) + len(END)
        previous = re.search(r"^## 最新版 (\d+\.\d+\.\d+)$", readme[i:j], re.M)
        if previous:
            known = flow.version(previous[1])
            flow.require(known <= flow.version(version), "README 已显示更高版本；不能覆盖")
            if known == flow.version(version):
                flow.require(readme[i:j] == latest, "README 同版本说明冲突")
        readme = readme[:i] + latest + readme[j:]
    else:
        first, sep, rest = readme.partition("\n")
        readme = f"{first}\n\n{latest}\n{sep}{rest}"
    header = f"## [{version}]"
    if re.search(rf"^{re.escape(header)}\s*$", changelog, re.M):
        matches = re.findall(rf"^{re.escape(header)}\s*$", changelog, re.M)
        flow.require(len(matches) == 1 and entry in changelog, "CHANGELOG 同版本说明冲突")
    else:
        first, sep, rest = changelog.partition("\n")
        changelog = f"{first}\n\n{entry}{sep}{rest}"
    return {"README.md": readme.replace("\n", readme_eol),
            "CHANGELOG.md": changelog.replace("\n", changelog_eol)}


def finish_display(batch, release, forge, directory, fixture):
    from release_resume import atomic, slot
    from release_transport import GitHubDisplay

    if not release["current"]:
        return {"status": "superseded", "version": release["version"], "client_notes": True}
    remote = fixture.display if fixture else GitHubDisplay(forge)
    head, current = remote.documents()
    documents = render(current["README.md"], current["CHANGELOG.md"], release)
    target = {"version": release["version"], "snapshot": release["snapshot"], "github_body": release["notes"],
              "notes_sha256": flow.sha(release["notes"].encode("utf-8")), "documents": documents}
    atomic(slot(directory, "display.json"), target)
    result = {"status": "complete", "version": release["version"], "client_notes": True,
              "notes_sha256": target["notes_sha256"]}
    git = remote.release(release, False)
    if git is None and not flow.approvals(batch, "github_release"):
        flow.check_expiry(batch)
        git = remote.release(release, True)
    result["github_release"] = git
    result["documents_live"] = current == documents
    if not result["documents_live"]:
        link = remote.docs_pr(release, head, documents, False)
        if link is None and not flow.approvals(batch, "push_release_docs"):
            flow.check_expiry(batch)
            link = remote.docs_pr(release, head, documents, True)
        result["docs_pr"] = link
        if link and not flow.approvals(batch, "merge_release_docs"):
            flow.check_expiry(batch)
            remote.merge_docs(link)
            _, refreshed = remote.documents()
            result["documents_live"] = refreshed == render(refreshed["README.md"], refreshed["CHANGELOG.md"], release)
    if not result["github_release"] or not result["documents_live"]:
        result["status"] = "pending"
        result["handoff"] = str(slot(directory, "display.json"))
        result["missing"] = [
            code for action in (
                ([] if result["github_release"] else ["github_release"])
                + ([] if result["documents_live"] else (["merge_release_docs"] if result.get("docs_pr") else ["push_release_docs"]))
            ) for code in flow.approvals(batch, action)]
    return result


class FixtureDisplay:
    def __init__(self, storage, persist, head):
        self.storage = storage
        self.persist = persist
        self.head = head
        self.data = storage.data.setdefault("display", {
            "documents": {"README.md": "# 工作台\n\n原说明。\n", "CHANGELOG.md": None}, "releases": {}, "prs": {}})
        self.events = storage.origin.events

    def documents(self):
        return self.head(), self.data["documents"].copy()

    def release(self, release, write):
        version = release["version"]
        record = {"url": f"https://github.example.test/releases/v{version}", "body": release["notes"],
                  "snapshot": release["snapshot"]}
        previous = self.data["releases"].get(version)
        if previous is None and write:
            self.data["releases"][version] = record
            self.events.append(("github_release", version))
            self.persist()
            previous = record
        flow.require(previous is None or previous == record, "夹具 GitHub Release 内容冲突")
        return previous["url"] if previous else None

    def docs_pr(self, release, head, documents, write):
        version = release["version"]
        old = self.data["prs"].get(version)
        if old is None and write:
            old = {"number": len(self.data["prs"]) + 1, "documents": documents, "merged": False}
            self.data["prs"][version] = old
            self.events.append(("push_release_docs", version))
            self.persist()
        flow.require(old is None or old["documents"] == documents, "夹具文档 PR 内容冲突")
        return {"number": old["number"], "url": f"https://github.example.test/pull/{old['number']}"} if old else None

    def merge_docs(self, link):
        for version, entry in self.data["prs"].items():
            if entry["number"] == link["number"] and not entry["merged"]:
                self.data["documents"] = entry["documents"]
                entry["merged"] = True
                self.events.append(("merge_release_docs", version))
                self.persist()
                return
