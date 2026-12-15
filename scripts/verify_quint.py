"""Run the development-only Quint suite and replay navigation traces via the C ABI."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from common import ROOT

FORMAL = ROOT / "formal"
CLI = FORMAL / "node_modules/@informalsystems/quint/dist/src/cli.js"
SPECS = ("caches", "decode", "navigation", "pool", "reader")


def run_check(args, *, summary, **kwargs):
    if not summary:
        return subprocess.run(args, **kwargs)
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **kwargs)
    if result.returncode:
        sys.stderr.buffer.write(result.stdout)
        sys.stderr.buffer.flush()
    return result


def verify(directory, models_only, summary, specs=None):
    scratch_env = dict(os.environ, TMP=str(directory), TEMP=str(directory), TMPDIR=str(directory))

    def quint(command, spec, *args):
        if not summary:
            print(f"\n{command} {spec.name}", flush=True)
        run_check(["node", CLI, command, spec, *args], cwd=directory,
                  env=scratch_env, summary=summary).check_returncode()

    tlc = ["--backend=tlc", f"--tlc-config={FORMAL / 'tlc.json'}", "--verbosity=3"]
    selected = SPECS if specs is None else dict.fromkeys(specs)
    for name in selected:
        spec = FORMAL / f"{name}.qnt"
        quint("typecheck", spec)
        emit_traces = spec.stem == "navigation" and not models_only
        test_args = ["--out-itf=case-{test}-{seq}.json"] if emit_traces else []
        quint("test", spec, "--backend=typescript", *test_args)
        run_args = ["--out-itf=sample-{seq}.json", "--n-traces=4"] if emit_traces else []
        quint("run", spec, "--backend=typescript", "--seed=0x51de", "--verbosity=1",
              "--max-samples=100", "--max-steps=30", *run_args)
        temporal = ["--temporal=dispatchReturns"] if spec.stem == "pool" else []
        quint("verify", spec, *tlc, *temporal)
        if spec.stem == "reader":
            quint("test", spec, "--main=fileDialogs", "--backend=typescript")
            quint("verify", spec, *tlc, "--main=fileDialogs")
            quint("verify", spec, *tlc, "--main=readerProgress",
                  "--temporal=finishesAfterLastRequest,publishesSuccessfulTranslation")
            quint("verify", spec, *tlc, "--main=readableDocument", "--temporal=showsTranslation")

    if models_only:
        return
    failures = []
    if "navigation" in selected:
        cases = sorted(directory.glob("case-*.json"))
        samples = sorted(directory.glob("sample-*.json"))
        if not cases or len(samples) != 4:
            raise RuntimeError("Quint did not produce the expected navigation traces")
        from replay_quint import replay
        try:
            replay(reader_library(), cases + samples, directory)
        except (AssertionError, RuntimeError, subprocess.CalledProcessError) as error:
            failures.append(f"C ABI replay: {error}")
    cargo = ["cargo", "test", "--locked", "--release"]
    if specs is None:
        if run_check([*cargo, "--workspace", "--no-fail-fast"], cwd=ROOT, summary=summary).returncode:
            failures.append("Rust workspace tests failed")
    elif "reader" in selected and sys.platform in ("win32", "darwin"):
        if run_check([*cargo, "-p", "pdf-windows-viewer", "file_dialog"],
                     cwd=ROOT, summary=summary).returncode:
            failures.append("Native file dialog tests failed")
    if "decode" in selected and os.environ.get("OPT_GGUF_TEST_MODEL"):
        if run_check([*cargo, "-p", "plamo3-translate-rs", "--test", "page_limit",
                      "--", "--ignored"], cwd=ROOT, summary=summary).returncode:
            failures.append("GGUF model token boundary test failed")
    if failures:
        raise RuntimeError("\n".join(failures))


def reader_library():
    result = subprocess.run(
        ["cargo", "build", "--locked", "--release", "-p", "pdf-reader",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, check=True, text=True, encoding="utf-8")
    for line in result.stdout.splitlines():
        artifact = json.loads(line)
        if artifact["reason"] == "compiler-artifact" and artifact["target"]["name"] == "pdf_reader":
            for filename in artifact["filenames"]:
                if Path(filename).suffix in (".dll", ".dylib"):
                    return filename
    raise RuntimeError("Cargo did not report a native pdf_reader library")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spec", choices=SPECS, nargs="+",
                        help="check selected specifications and skip workspace-wide Rust tests")
    parser.add_argument("--summary", action="store_true",
                        help="show Quint and Cargo test output only for failed commands")
    parser.add_argument("--models-only", action="store_true",
                        help="run Quint checks without building the native reader")
    args = parser.parse_args()
    if not args.models_only and (args.spec is None or "navigation" in args.spec) and not __debug__:
        parser.exit(1, "Run without Python -O so the ABI replay assertions are enabled.\n")
    if not CLI.is_file():
        parser.exit(1, "Install the locked development tools with: npm ci --prefix formal\n")
    try:
        with tempfile.TemporaryDirectory(prefix="pdf-viewer-quint-") as directory:
            verify(Path(directory), args.models_only, args.summary, args.spec)
    except (OSError, RuntimeError, AssertionError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
    print("\nVerification passed.")


if __name__ == "__main__":
    main()
