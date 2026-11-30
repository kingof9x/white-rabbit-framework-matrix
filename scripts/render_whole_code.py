"""Makes the website's "whole code" pages (docs/code/<crate>.html) with Andrej Karpathy's rendergit.

Each Rust crate becomes one long page: every file of the crate, syntax-highlighted, with a sidebar of
files and an "LLM" view that holds the same code as plain text to paste into an AI assistant. The pages
are restyled to match the website (dark, with a bar linking back to the rest of the site).

rendergit (https://github.com/karpathy/rendergit, 0BSD licence) is used as a library, not copied:

    pip install "git+https://github.com/karpathy/rendergit@14d7a58c0f4d815a3447f25e9ef1088c7e9ade84"
    python scripts/render_whole_code.py

Only files committed to git are rendered (each crate is exported with `git archive`), so build output or
local files never end up on the website. Run it again after code changes to refresh the pages; the
landing page (docs/the-whole-code.html) shows the commit they were made from.
"""

import functools
import json
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile
import io

import rendergit
from pygments.formatters import HtmlFormatter

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "code"
REPO = "https://github.com/kingof9x/white-rabbit-framework-matrix"
CRATES = ["wr-core", "wr-panel", "wr-music", "wr-keyboard", "wr-monitor", "wr-window"]
# effects.rs, the biggest file, is about 110 KB; rendergit's default limit (50 KB) would skip it.
MAX_BYTES = 400 * 1024

# Dark code colours to match the site
rendergit.HtmlFormatter = functools.partial(HtmlFormatter, style="github-dark")

# Dark theme over rendergit's own (light) styles, plus the site's bar at the top.
SITE_CSS = """
<style>
  :root { color-scheme: dark; }
  body { background:#0c0d10; color:#eceef2; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Inter,Roboto,sans-serif; }
  a { color:#c9d4ff; }
  .sitebar { position:sticky; top:0; z-index:20; display:flex; flex-wrap:wrap; align-items:center; gap:6px 18px;
    padding:10px 16px; background:rgba(12,13,16,.92); backdrop-filter:blur(8px); border-bottom:1px solid #2a2e37; font-size:14px; }
  .sitebar b { color:#eceef2; margin-right:auto; }
  .sitebar a { color:#9aa1ad; text-decoration:none; }
  .sitebar a:hover { color:#eceef2; }
  #sidebar { background:#14161b; border-right:1px solid #2a2e37; top:45px; height:calc(100vh - 45px); }
  .toc a { color:#c9d4ff; }
  .muted, .meta small, .counts, .copy-hint { color:#9aa1ad; }
  pre { background:#0a0b0d; border:1px solid #2a2e37; }
  .highlight pre { background:#0a0b0d; }
  .file-section { border-top:1px solid #2a2e37; scroll-margin-top:50px; }
  .file-section h2 { font-family:ui-monospace,Consolas,monospace; font-size:1rem; color:#eceef2; }
  .skip-list code { background:#14161b; }
  .toggle-btn { background:#181b21; color:#eceef2; border-color:#2a2e37; }
  .toggle-btn.active { background:#f2f2f2; color:#0c0d10; border-color:#f2f2f2; }
  .toggle-btn:hover:not(.active) { background:#20242c; }
  #llm-text { background:#0a0b0d; color:#eceef2; border-color:#2a2e37; }
  main.container { min-width:0; max-width:1100px; width:100%; box-sizing:border-box; }
  .meta { overflow-wrap:anywhere; }
  @media (max-width:999px) { .page { grid-template-columns:1fr; } #sidebar { display:none; } }
</style>
"""


def git(*args):
    return subprocess.check_output(["git", "-C", str(ROOT), *args], text=True).strip()


def export(crate: str, into: pathlib.Path) -> pathlib.Path:
    """The crate's committed files, in a fresh folder."""
    data = subprocess.check_output(["git", "-C", str(ROOT), "archive", "HEAD", f"rust/{crate}"])
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        tar.extractall(into, filter="data")
    return into / "rust" / crate


def render(crate: str, sha: str) -> dict:
    with tempfile.TemporaryDirectory() as tmp:
        folder = export(crate, pathlib.Path(tmp))
        infos = rendergit.collect_files(folder, MAX_BYTES)
        page = rendergit.build_html(f"{REPO}/tree/{sha}/rust/{crate}", folder, sha, infos)
        files = [i for i in infos if i.decision.include]
        lines = sum(len(rendergit.read_text(i.path).splitlines()) for i in files)
        skipped = [i.rel for i in infos if not i.decision.include]
    # Pygments wraps every run of spaces in its own span; the plain spaces look the same and save
    # about a fifth of the page.
    page = re.sub(r'<span class="w">(\s+)</span>', r"\1", page)
    page = page.replace("<title>Flattened repo", f"<title>White Rabbit {crate}, the whole code")
    page = page.replace("</head>", SITE_CSS + "</head>", 1)
    bar = (
        f'<div class="sitebar"><b>White Rabbit · {crate}</b>'
        f'<a href="../the-whole-code.html">&larr; All crates</a>'
        f'<a href="../reading-the-code.html">Level 2</a>'
        f'<a href="../how-it-works.html">Level 1</a>'
        f'<a href="../index.html">Home</a></div>'
    )
    page = page.replace("<body>", "<body>\n" + bar, 1)
    (OUT / f"{crate}.html").write_text(page, encoding="utf-8")
    return {"crate": crate, "files": len(files), "lines": lines, "bytes": len(page.encode()), "skipped": skipped}


def main() -> int:
    OUT.mkdir(parents=True, exist_ok=True)
    sha = git("rev-parse", "HEAD")
    date = git("show", "-s", "--format=%cs", "HEAD")
    summary = {"commit": sha, "date": date, "crates": [render(c, sha) for c in CRATES]}
    (OUT / "summary.json").write_text(json.dumps(summary, indent=1) + "\n", encoding="utf-8")
    for c in summary["crates"]:
        print(f"{c['crate']:12} {c['files']:3} files {c['lines']:6} lines {c['bytes'] / 1e6:5.1f} MB  skipped {c['skipped']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
