# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Initial project structure for Python migration of vttctl.
- Basic directory layout for CLI, services, utils, models, and tests.
- Initial `requirements.txt`, `.gitignore`, and `CHANGELOG.md`.
- Basic CLI structure using Click, including a main command group and a `--version` option.
- Entry point script `vttctl.py`.
- `vttctl.services.config_manager`: Manages application settings using Pydantic and .env files.
- `vttctl.utils.logging`: Provides colored console logging using Python's `logging` and `rich`.
- `vttctl.utils.system`: Offers system utilities for shell command execution and OS/network information.
- Added `psutil` to `requirements.txt` for system information.
- Unit tests for basic CLI structure (`tests/cli/test_main.py`).
- Unit tests for `ConfigManager` (`tests/services/test_config_manager.py`).
- Unit tests for logging utilities (`tests/utils/test_logging.py`).
- Unit tests for `SystemUtils` (`tests/utils/test_system.py`).
- Added `run_tests.sh` script for executing unit tests with pytest.
