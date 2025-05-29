import click

# Placeholder for application version. This should ideally be managed
# by a single source of truth, e.g., a __version__ variable in the
# main package or dynamically from package metadata.
__version__ = "0.1.0-alpha"

@click.group()
@click.version_option(__version__, "-v", "--version", prog_name="vttctl.py")
def cli() -> None:
    """
    VTT Control (vttctl.py)

    A Python-based tool to manage FoundryVTT server instances.
    This tool aims to replicate and enhance the functionalities of vttctl.sh.
    """
    pass

if __name__ == '__main__':
    cli()
