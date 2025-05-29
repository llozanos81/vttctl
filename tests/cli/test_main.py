import pytest
from click.testing import CliRunner
from vttctl.cli.main import cli, __version__

def test_cli_version_option():
    """
    Test that the --version option returns the correct version string.
    """
    runner = CliRunner()
    result = runner.invoke(cli, ['--version'])
    assert result.exit_code == 0
    # Click's output is typically: <prog_name>, version <version_string>
    expected_output_part = f"vttctl.py, version {__version__}" # Changed 'cli.name' to 'vttctl.py'
    assert expected_output_part in result.output

def test_cli_help_option():
    """
    Test that the --help option works and shows basic usage.
    """
    runner = CliRunner()
    result = runner.invoke(cli, ['--help'])
    assert result.exit_code == 0
    assert "Usage: cli [OPTIONS] COMMAND [ARGS]..." in result.output
    assert "VTT Control (vttctl.py)" in result.output
