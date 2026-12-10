"""Keep apt and pip installs across workspace rebuilds.

The `apt`, `apt-get`, `pip` and `pip3` wrappers in /opt/jammy-workspace/bin run the real command and then call
`record`, which keeps the installed package names in lists on the `home` volume (/home/agent/.jammy). When the
container starts, `restore` installs whatever on those lists is missing, so packages come back after the image is
pulled again or the container is recreated. Removing a package with apt or pip takes it off the list, and the lists
are plain text that the agent or the user can edit.

Stdlib only: the apt wrapper runs this as root with the system python3, outside both venvs.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

STATE_DIR = Path(os.environ.get("JAMMY_PACKAGES_DIR", "/home/agent/.jammy"))
APT_LIST = "apt-packages.txt"
PIP_LIST = "pip-packages.txt"
APT = "/usr/bin/apt-get"
VENV_PYTHON = "/opt/venv/bin/python"
HEADER = {
    APT_LIST: "# apt packages Jammy reinstalls when the workspace is recreated. One per line; delete a line to stop.\n",
    PIP_LIST: "# pip packages Jammy reinstalls into /opt/venv when the workspace is recreated. One per line; delete a line to stop.\n",
}

APT_ADD = {"install", "reinstall"}
APT_REMOVE = {"remove", "purge", "autoremove", "autopurge"}
APT_VALUE_OPTIONS = {"-o", "-c", "-t", "--option", "--config-file", "--target-release", "--default-release", "-a", "--host-architecture"}
APT_DRY_RUN = {"-s", "--simulate", "--just-print", "--dry-run", "--recon", "--no-act", "-d", "--download-only", "--print-uris"}
APT_NAME = re.compile(r"^[a-z0-9][a-z0-9+.\-]*(:[a-z0-9]+)?([=/][A-Za-z0-9+.:~\-]+)?$")

PIP_VALUE_OPTIONS = {
    "-r", "--requirement", "-c", "--constraint", "-e", "--editable", "-i", "--index-url", "--extra-index-url",
    "-f", "--find-links", "--src", "--upgrade-strategy", "--progress-bar", "--log", "--proxy", "--retries",
    "--timeout", "--exists-action", "--trusted-host", "--cert", "--client-cert", "--cache-dir", "--no-binary",
    "--only-binary", "--config-settings", "-C", "--global-option", "--report", "--python", "--platform",
    "--python-version", "--implementation", "--abi", "--keyring-provider", "--use-feature", "--use-deprecated",
    "--group",
}
# Installs that don't land in the venv, or don't install at all, are not recorded.
PIP_ELSEWHERE = {"-t", "--target", "--prefix", "--root", "--user", "--dry-run", "--download", "-d"}
PIP_NAME = re.compile(r"^([A-Za-z0-9][A-Za-z0-9._\-]*)(\[[^\]]*\])?\s*(.*)$")
PIP_DIRECT = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._\-]*(\[[^\]]*\])?\s*@")
PIP_SKIP = {"pip"}


def apt_key(spec: str) -> str:
    return re.split(r"[=/]", spec, maxsplit=1)[0].lower()


def pip_key(spec: str) -> str:
    match = PIP_NAME.match(spec)
    name = match.group(1) if match else spec
    return re.sub(r"[-_.]+", "-", name).lower()


def parse_apt(args: list[str]) -> tuple[str, list[str]]:
    """What a successful apt/apt-get command did to the list: ("add" | "remove" | "", package specs)."""
    action, names, skip = "", [], False
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in APT_VALUE_OPTIONS:
            skip = True
            continue
        if arg in APT_DRY_RUN:
            return "", []
        if arg.startswith("-"):
            continue
        if not action:
            if arg in APT_ADD:
                action = "add"
            elif arg in APT_REMOVE:
                action = "remove"
            else:
                return "", []
            continue
        # Local .deb files and apt's "pkg-" / "pkg+" suffixes can't be replayed by name.
        if APT_NAME.match(arg) and not arg.endswith(("-", "+", ".deb")):
            names.append(arg)
    return action, names


def parse_pip(args: list[str]) -> tuple[str, list[str]]:
    """What a successful pip command did to the list: ("add" | "remove" | "", requirement specs)."""
    action, names, skip = "", [], False
    for arg in args:
        if skip:
            skip = False
            continue
        option = arg.split("=", 1)[0]
        if option in PIP_ELSEWHERE:
            return "", []
        if arg in PIP_VALUE_OPTIONS:
            skip = True
            continue
        if arg.startswith("-"):
            continue
        if not action:
            if arg == "install":
                action = "add"
            elif arg == "uninstall":
                action = "remove"
            else:
                return "", []
            continue
        # Paths, wheels and bare URLs have no name to check on restore, so only named requirements are kept.
        if arg.startswith((".", "/", "~")) or arg.endswith((".whl", ".tar.gz", ".zip")):
            continue
        if not PIP_NAME.match(arg) or ("://" in arg and not PIP_DIRECT.match(arg)):
            continue
        if pip_key(arg) not in PIP_SKIP:
            names.append(arg)
    return action, names


def read_list(path: Path) -> list[str]:
    try:
        lines = path.read_text().splitlines()
    except FileNotFoundError:
        return []
    return [line.strip() for line in lines if line.strip() and not line.lstrip().startswith("#")]


def update_list(path: Path, action: str, specs: list[str], key) -> None:
    if not action or not specs:
        return
    entries = read_list(path)
    touched = {key(spec) for spec in specs}
    kept = [entry for entry in entries if key(entry) not in touched]
    if action == "add":
        kept += list(dict.fromkeys(specs))
    if kept == entries:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(".tmp")
    temp.write_text(HEADER[path.name] + "".join(f"{entry}\n" for entry in kept))
    os.replace(temp, path)
    if os.geteuid() == 0:
        # The apt wrapper runs under sudo; keep the folder and list editable by the agent.
        stat = path.parent.parent.stat()
        for target in (path.parent, path):
            os.chown(target, stat.st_uid, stat.st_gid)


def record(tool: str, args: list[str]) -> None:
    if tool in ("apt", "apt-get"):
        action, specs = parse_apt(args)
        update_list(STATE_DIR / APT_LIST, action, specs, apt_key)
    elif tool in ("pip", "pip3"):
        action, specs = parse_pip(args)
        update_list(STATE_DIR / PIP_LIST, action, specs, pip_key)


def installed_apt() -> set[str]:
    out = subprocess.run(
        ["dpkg-query", "-W", "-f", "${Package} ${db:Status-Status}\n"], capture_output=True, text=True, check=False
    ).stdout
    return {name for name, _, status in (line.partition(" ") for line in out.splitlines()) if status == "installed"}


def installed_pip() -> set[str]:
    code = "import importlib.metadata as m\nfor d in m.distributions(): print(d.metadata['Name'])"
    out = subprocess.run([VENV_PYTHON, "-c", code], capture_output=True, text=True, check=False).stdout
    return {pip_key(name) for name in out.split()}


def missing(entries: list[str], installed: set[str], key) -> list[str]:
    return [entry for entry in entries if key(entry).split(":", 1)[0] not in installed and key(entry) not in installed]


def install_each(command: list[str], specs: list[str]) -> None:
    """Install everything in one go; if that fails, one at a time so one bad name doesn't block the rest."""
    if subprocess.run(command + specs, check=False).returncode == 0 or len(specs) == 1:
        return
    for spec in specs:
        if subprocess.run(command + [spec], check=False).returncode != 0:
            print(f"jammy: couldn't reinstall {spec}; remove it from the list to stop trying", file=sys.stderr)


def restore() -> None:
    apt = read_list(STATE_DIR / APT_LIST)
    apt = missing(apt, installed_apt(), apt_key) if apt else []
    if apt:
        print(f"jammy: reinstalling apt packages: {' '.join(apt)}", file=sys.stderr)
        sudo = [] if os.geteuid() == 0 else ["sudo", "-n"]
        subprocess.run(sudo + [APT, "update", "-qq"], check=False)
        install_each(sudo + [APT, "install", "-y", "-q"], apt)
    pip = read_list(STATE_DIR / PIP_LIST)
    pip = missing(pip, installed_pip(), pip_key) if pip else []
    if pip:
        print(f"jammy: reinstalling pip packages: {' '.join(pip)}", file=sys.stderr)
        install_each([VENV_PYTHON, "-m", "pip", "install", "-q", "--no-input"], pip)


def main(argv: list[str]) -> int:
    try:
        if argv[:1] == ["record"] and len(argv) >= 2:
            record(argv[1], argv[2:])
        elif argv[:1] == ["restore"]:
            restore()
        else:
            print("usage: packages.py record <apt|apt-get|pip|pip3> ARGS... | restore", file=sys.stderr)
            return 2
    except OSError as error:
        print(f"jammy: couldn't update the package list: {error}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
