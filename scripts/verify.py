"""Validate native release archives before publishing."""

from pathlib import Path
import hashlib
import json
import tarfile
import tomllib

root = Path(__file__).resolve().parents[1]
dist = root / "dist"
author = json.loads((root / "plugin.json").read_text())
cargo = tomllib.loads((root / "Cargo.toml").read_text())
version = author["version"]
if version != cargo["package"]["version"]:
    raise ValueError("Version mismatch")
checksums = []
web = {}
for cpu, machine in (("x86_64", 62), ("aarch64", 183)):
    filename = f"ztyawc.session-guard-{version}-{cpu}-unknown-linux-gnu.tar.gz"
    archive = dist / filename
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    line = f"{digest}  {filename}"
    if (dist / (filename + ".sha256")).read_text().strip() != line:
        raise ValueError(f"Bad checksum for {filename}")
    with tarfile.open(archive, "r:gz") as plugin:
        manifest = json.load(plugin.extractfile("plugin.json"))
        package = manifest["package"]
        for field in ("name", "publisher", "version", "main", "engines", "resources", "state", "configurationSchema"):
            if manifest[field] != author[field]:
                raise ValueError(f"Manifest mismatch for {field}")
        if package["protocolVersion"] != 9 or package["target"] != {"os":"linux", "architecture":cpu}:
            raise ValueError("Incompatible protocol or platform")
        capabilities = manifest["contributes"]
        if ({k: v["version"] for k, v in capabilities.items()} != {"management": 2, "middleware": 7, "scheduler": 4, "observer": 2}
                or any(sorted(capabilities["middleware"][field]) != sorted(author["contributes"]["middleware"][field])
                       for field in ("stages", "httpPaths", "websocketErrorCodes", "inputFormats", "outputFormats"))):
            raise ValueError("Unexpected plugin capabilities")
        files = {author["main"], *author["resources"]}
        if (set(package["files"]) != files
                or sorted(plugin.getnames()) != sorted(files | {"plugin.json"})):
            raise ValueError("Unexpected package contents")
        for name in files:
            data = plugin.extractfile(name).read()
            if not data or hashlib.sha256(data).hexdigest() != package["files"][name]:
                raise ValueError(f"Broken resource {name}")
            if name == "bin/plugin":
                if data[:6] != b"\x7fELF\x02\x01" or int.from_bytes(data[18:20], "little") != machine:
                    raise ValueError("Wrong binary architecture")
            elif web.setdefault(name, data) != data:
                raise ValueError(f"Different frontend across architectures for {name}")
    checksums.append(line)
(dist / "checksums.txt").write_text("\n".join(checksums) + "\n")
print("\n".join(checksums))
