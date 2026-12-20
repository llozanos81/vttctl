import sys
import os
sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..'))

from click.testing import CliRunner

from vttctl.cli.main import cli, __version__


def test_cli_no_args_shows_help():
    result = CliRunner().invoke(cli, [])
    assert "VTT Control" in result.output


def test_cli_version_option():
    result = CliRunner().invoke(cli, ["--version"])
    assert result.exit_code == 0
    assert __version__ in result.output
