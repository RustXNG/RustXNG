"""List catalog pages to index, shallow paths first within each host."""

import collections
import gzip
import sys
from pathlib import Path
from urllib.parse import urlsplit

CATALOG = Path(__file__).resolve().parents[1] / "data/doc-catalog.tsv.gz"


def seeds(limit: int) -> list[str]:
    hosts: dict[str, list[str]] = collections.defaultdict(list)
    with gzip.open(CATALOG, "rt", encoding="utf-8") as lines:
        for line in lines:
            url = line.rstrip("\n").split("\t")[2]
            hosts[urlsplit(url).netloc].append(url)
    for urls in hosts.values():
        urls.sort(key=lambda u: (urlsplit(u).path.strip("/").count("/"), len(u), u))
    # Interleave hosts so an interrupted crawl still covers every site.
    return [urls[i] for i in range(limit) for urls in hosts.values() if i < len(urls)]


if __name__ == "__main__":
    print(*seeds(int(sys.argv[1]) if len(sys.argv) > 1 else 2500), sep="\n")
