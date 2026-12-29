"""Exercise the installed commands without launching a desktop or touching user settings."""
import configparser
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile

root = Path(__file__).resolve().parent
binary = Path(sys.argv[1]).resolve()
commands = set()
for subcommand in ("compress", "extract-choose", "extract-here"):
    subprocess.run([binary, subcommand, "--help"], check=True, stdout=subprocess.DEVNULL)
for service in (root / "dolphin").glob("*.desktop"):
    ini = configparser.ConfigParser(interpolation=None)
    ini.read(service)
    for action in ini["Desktop Entry"]["Actions"].strip(";").split(";"):
        commands.add(ini["Desktop Action " + action]["Exec"])
assert commands == {
    "warchiver compress -- %F",
    "warchiver extract-choose -- %F",
    "warchiver extract-here -- %F",
    "warchiver extract-here --single-folder -- %F",
}

with tempfile.TemporaryDirectory() as temp:
    home = Path(temp)
    config = home / "Thunar/uca.xml"
    config.parent.mkdir()
    original = b"<actions><!--keep--><action><unique-id>mine</unique-id><name>Mine</name></action></actions>"
    config.write_bytes(original)

    def edit(action, success=True):
        env = dict(os.environ, XDG_CONFIG_HOME=temp, XDG_CONFIG_DIRS=temp)
        result = subprocess.run([sys.executable, root / "thunar/warchiver-thunar", action],
                                env=env, capture_output=True)
        assert (result.returncode == 0) == success, result.stderr

    edit("install")
    assert next(config.parent.glob("uca.xml.bak-*")).read_bytes() == original
    installed = config.read_bytes()
    edit("install")
    assert config.read_bytes() == installed
    tree = ET.parse(config)
    assert len(tree.findall("action")) == 5
    assert {node.text for node in tree.findall("action/command")} == commands
    edit("remove")
    assert ET.parse(config).findtext("action/unique-id") == "mine"
    assert len(ET.parse(config).findall("action")) == 1
    assert b"<!--keep-->" in config.read_bytes()
    config.write_bytes(b"<broken>")
    edit("install", success=False)
    assert config.read_bytes() == b"<broken>"

    archives = []
    for folder in ("first folder", "čaj & mleko"):
        parent = home / folder
        parent.mkdir()
        archive = parent / "-a 'b'.zip"
        with zipfile.ZipFile(archive, "w") as z:
            z.writestr("file.txt", folder)
        archives.append(archive)
    for single in (True, False):
        args = [binary, "extract-here", "--headless"]
        if single:
            args.append("--single-folder")
        subprocess.run([*args, "--", *archives], check=True)
        for archive in archives:
            dest = archive.parent if single else archive.with_suffix("")
            assert (dest / "file.txt").read_text() == archive.parent.name
print("Desktop actions OK")
