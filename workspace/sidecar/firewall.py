"""The workspace's outbound firewall. It runs in the `firewall` container, which owns the network namespace that the
workspace joins (`network_mode: service:firewall`). Only this container has NET_ADMIN, so nothing in the workspace,
`sudo` included, can change these rules. It reads the policy from a read-only mount of `firewall/` on the host.

By default the workspace can reach the public internet and the containers on its own Compose networks, but not the
Docker host (the networks' gateways) or private, link-local and similar ranges (your LAN). `allow` lines in the
policy open specific hosts and ports; `block` lines close more, such as the host's public address.

    python3 -I firewall.py run      apply now, then re-apply whenever the policy, DNS or networks change
    python3 -I firewall.py show     print the rules it would apply
"""

import ipaddress
import json
import os
import re
import socket
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

CHAIN = "JAMMY-WORKSPACE"
POLICY = Path(os.environ.get("WORKSPACE_FIREWALL_POLICY", "/etc/jammy-firewall/policy.conf"))
READY = Path("/run/jammy-firewall/ready")
INTERVAL = 10

PRIVATE = {
    4: ["0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "172.16.0.0/12",
        "192.0.0.0/24", "192.168.0.0/16", "198.18.0.0/15", "224.0.0.0/4", "240.0.0.0/4"],
    6: ["::/128", "::ffff:0:0/96", "64:ff9b::/96", "100::/64", "fc00::/7", "fe80::/10", "fec0::/10", "ff00::/8"],
}
Network = ipaddress.IPv4Network | ipaddress.IPv6Network


@dataclass
class Rule:
    action: str  # allow or block
    target: str  # host name, address or CIDR, as written
    ports: str | None = None  # "443" or "8000:8100" (iptables syntax)
    protocols: tuple[str, ...] = ("tcp", "udp")
    line: int = 0


@dataclass
class Policy:
    rules: list[Rule] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)


def enabled(value: str | None) -> bool:
    return (value or "on").strip().lower() not in ("off", "false", "0", "no")


PORT = re.compile(r"^(\d{1,5})(?:-(\d{1,5}))?(?:/(tcp|udp))?$")


def parse_policy(text: str) -> Policy:
    """One rule per line: `allow|block <host|address|CIDR> [port[-port][/tcp|/udp]]`. `#` starts a comment."""
    policy = Policy()
    for number, raw in enumerate(text.splitlines(), 1):
        words = raw.split("#", 1)[0].split()
        if not words:
            continue
        if words[0].lower() not in ("allow", "block") or len(words) not in (2, 3):
            policy.errors.append(f"line {number}: expected `allow|block <host> [port]`, got {raw.strip()!r}")
            continue
        rule = Rule(words[0].lower(), words[1], line=number)
        if not re.fullmatch(r"[A-Za-z0-9.:_/\-]+", rule.target):
            policy.errors.append(f"line {number}: {rule.target!r} isn't a host name, address or CIDR")
            continue
        if len(words) == 3:
            match = PORT.match(words[2].lower())
            low, high = (int(match[1]), int(match[2] or match[1])) if match else (0, 0)
            if not match or not 0 < low <= high <= 65535:
                policy.errors.append(f"line {number}: {words[2]!r} isn't a port, a range like 8000-8100, or port/tcp")
                continue
            rule.ports = str(low) if low == high else f"{low}:{high}"
            if match[3]:
                rule.protocols = (match[3],)
        policy.rules.append(rule)
    return policy


def resolve(target: str) -> tuple[list[Network], str | None]:
    """A CIDR or address as is, or every address a host name resolves to now."""
    try:
        return [ipaddress.ip_network(target, strict=False)], None
    except ValueError:
        pass
    try:
        infos = socket.getaddrinfo(target, None, type=socket.SOCK_STREAM)
    except OSError as error:
        return [], f"couldn't resolve {target}: {error}"
    addresses = sorted({ipaddress.ip_address(info[4][0].split("%")[0]) for info in infos}, key=str)
    return [ipaddress.ip_network(address) for address in addresses], None


@dataclass
class Interfaces:
    """What this network namespace is attached to: its Compose networks and their gateways (the Docker host)."""
    subnets: list[Network] = field(default_factory=list)
    gateways: list[Network] = field(default_factory=list)


def interfaces(addr_json: str, route_json: str, route6_json: str = "[]") -> Interfaces:
    """From `ip -j addr`, `ip -j route` and `ip -j -6 route`. Docker gives each network's gateway the first address
    of its subnet unless told otherwise, and the default route names the main one."""
    found = Interfaces()
    for link in json.loads(addr_json or "[]"):
        if link.get("ifname") == "lo" or "LOOPBACK" in link.get("flags", []):
            continue
        for info in link.get("addr_info", []):
            if info.get("scope") == "link":
                continue
            subnet = ipaddress.ip_network(f"{info['local']}/{info['prefixlen']}", strict=False)
            if subnet.num_addresses < 4 or subnet in found.subnets:
                continue
            found.subnets.append(subnet)
            first = ipaddress.ip_network(subnet.network_address + 1)
            if first not in found.gateways:
                found.gateways.append(first)
    for route in json.loads(route_json or "[]") + json.loads(route6_json or "[]"):
        if route.get("dst") == "default" and route.get("gateway"):
            gateway = ipaddress.ip_network(route["gateway"].split("%")[0])
            if gateway not in found.gateways:
                found.gateways.append(gateway)
    return found


def dns_servers(resolv_conf: str) -> list[Network]:
    """Docker's DNS at 127.0.0.11 forwards from this namespace to the servers it notes as `# ExtServers: [...]`
    (`host(...)` ones are asked from the host's namespace instead). They are often your router, so they stay
    reachable on port 53."""
    servers = []
    for line in resolv_conf.splitlines():
        line = line.strip()
        if line.startswith("# ExtServers:"):
            servers += re.findall(r"(?<![(\w])([0-9a-fA-F.:]+)(?=[\s\]])", line.split(":", 1)[1])
        elif line.startswith("nameserver"):
            servers += line.split()[1:2]
    found = []
    for server in servers:
        try:
            network = ipaddress.ip_network(server)
        except ValueError:
            continue
        if not network.network_address.is_loopback and network not in found:
            found.append(network)
    return found


def build(policy: Policy, nets: Interfaces, dns: list[Network]) -> tuple[dict[int, str], list[str]]:
    """iptables-restore input for IPv4 and IPv6, and the problems found on the way. Order: loopback and replies,
    then `allow` lines, then the gateways and `block` lines, then the Compose networks, then private ranges."""
    notes = list(policy.errors)
    lines: dict[int, list[str]] = {4: [], 6: []}

    def add(version: int, rule: str) -> None:
        lines[version].append(f"-A {CHAIN} {rule}")

    for version in (4, 6):
        add(version, "-o lo -j ACCEPT")
        add(version, "-m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT")
    add(6, "-p ipv6-icmp -d fe80::/10 -j ACCEPT")
    add(6, "-p ipv6-icmp -d ff02::/16 -j ACCEPT")
    for server in dns:
        for protocol in ("udp", "tcp"):
            add(server.version, f"-d {server} -p {protocol} --dport 53 -j ACCEPT")

    reject = {4: "-j REJECT --reject-with icmp-port-unreachable", 6: "-j REJECT --reject-with icmp6-port-unreachable"}
    accept = {4: "-j ACCEPT", 6: "-j ACCEPT"}

    def emit(action: str, target: dict[int, str]) -> None:
        for rule in policy.rules:
            if rule.action != action:
                continue
            networks, error = resolve(rule.target)
            if error:
                notes.append(f"line {rule.line}: {error}")
            for network in networks:
                if rule.ports is None:
                    add(network.version, f"-d {network} {target[network.version]}")
                else:
                    for protocol in rule.protocols:
                        add(network.version, f"-d {network} -p {protocol} --dport {rule.ports} {target[network.version]}")

    emit("allow", accept)
    for gateway in nets.gateways:
        add(gateway.version, f"-d {gateway} {reject[gateway.version]}")
    emit("block", reject)
    for subnet in nets.subnets:
        add(subnet.version, f"-d {subnet} -j ACCEPT")
    for version in (4, 6):
        for cidr in PRIVATE[version]:
            add(version, f"-d {cidr} {reject[version]}")
    return {v: f"*filter\n:{CHAIN} - [0:0]\n" + "\n".join(lines[v]) + "\nCOMMIT\n" for v in (4, 6)}, notes


def run(command: list[str], stdin: str | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(command, input=stdin, capture_output=True, text=True, timeout=30)


def tool(version: int) -> str:
    return "iptables" if version == 4 else "ip6tables"


def apply(rulesets: dict[int, str]) -> None:
    """Swap in the new chain atomically, then make sure OUTPUT jumps to it first. IPv6 may be off in the namespace,
    in which case its failure is only logged."""
    for version, ruleset in rulesets.items():
        result = run([f"{tool(version)}-restore", "--noflush"], ruleset)
        if result.returncode == 0:
            jump = [tool(version), "-w", "5"]
            if run(jump + ["-C", "OUTPUT", "-j", CHAIN]).returncode != 0:
                result = run(jump + ["-I", "OUTPUT", "1", "-j", CHAIN])
        if result.returncode != 0:
            message = f"{tool(version)}: {result.stderr.strip() or 'failed'}"
            if version == 4:
                raise RuntimeError(message)
            log(f"IPv6 rules not applied ({message})")


def remove() -> None:
    for version in (4, 6):
        base = [tool(version), "-w", "5"]
        while run(base + ["-D", "OUTPUT", "-j", CHAIN]).returncode == 0:
            pass
        run(base + ["-F", CHAIN])
        run(base + ["-X", CHAIN])


def current() -> tuple[dict[int, str], list[str]]:
    policy = parse_policy(POLICY.read_text()) if POLICY.is_file() else Policy()
    if not POLICY.is_file():
        log(f"no policy file at {POLICY}; using the defaults")
    nets = interfaces(run(["ip", "-j", "addr"]).stdout, run(["ip", "-j", "route"]).stdout,
                      run(["ip", "-j", "-6", "route"]).stdout)
    resolv = Path("/etc/resolv.conf")
    return build(policy, nets, dns_servers(resolv.read_text() if resolv.is_file() else ""))


def log(message: str) -> None:
    print(f"jammy-firewall: {message}", file=sys.stderr, flush=True)


def ready() -> None:
    READY.parent.mkdir(parents=True, exist_ok=True)
    READY.touch()


def main(argv: list[str]) -> int:
    if argv[1:2] == ["show"]:
        rulesets, notes = current()
        for note in notes:
            log(note)
        print(rulesets[4] + rulesets[6], end="")
        return 0
    if not enabled(os.environ.get("WORKSPACE_FIREWALL")):
        remove()
        log("WORKSPACE_FIREWALL=off: the workspace can reach the host and the LAN")
        ready()
        while True:
            time.sleep(3600)
    applied, reported = None, None
    while True:
        try:
            rulesets, notes = current()
            if notes != reported:
                for note in notes:
                    log(f"policy: {note}")
                reported = notes
            if rulesets != applied:
                apply(rulesets)
                log("rules applied" if applied is None else "rules updated")
                applied = rulesets
                ready()
        except Exception as error:  # keep the last rules and the namespace; try again next round
            log(f"couldn't apply the rules, keeping the previous ones: {error}")
        time.sleep(INTERVAL)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
