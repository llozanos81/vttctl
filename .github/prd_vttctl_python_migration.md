> **Superseded.** The Python migration described here was abandoned for a Go
> rewrite. See [docs/adr/0001-go-rewrite.md](../docs/adr/0001-go-rewrite.md).
> This document is kept for history only.

# Product Requirements Document: vttctl.py

## 1. Introduction

### 1.1 Purpose of the Product

    This document outlines the requirements for migrating the existing vttctl.sh bash script to a Python-based application, vttctl.py. The primary goal is to enhance maintainability, modularity, testability, and extensibility of the `vttctl` tool, which manages FoundryVTT server instances.

### 1.2 Scope

    The new vttctl.py application will replicate all functionalities of the current vttctl.sh script. This includes, but is not limited to, starting, stopping, managing backups, checking status, downloading, building, and configuring FoundryVTT Docker containers and related services. The migration will focus on a command-line interface (CLI) initially. Future enhancements may include a web-based UI or a REST API, and the Python migration should lay a foundation that facilitates such extensions without major refactoring of the core logic.

### 1.3 Definitions, Acronyms, and Abbreviations

    *   **PRD:** Product Requirements Document
    *   **VTT:** Virtual Tabletop
    *   **FoundryVTT:** A specific virtual tabletop software
    *   **CLI:** Command Line Interface
    *   **UI/UX:** User Interface / User Experience
    *   **API:** Application Programming Interface
    *   **vttctl:** VTT Control (the name of the tool)

### 2. Objectives

#### 2.1 Business Objectives

    *   Improve long-term maintainability and reduce the complexity of adding new features.
    *   Enhance code readability and organization.
    *   Facilitate easier onboarding for new contributors.
    *   Enable more robust error handling and logging.
    *   Allow for easier integration with other Python tools or libraries in the future.

#### 2.2 Product Objectives

    *   Achieve feature parity with vttctl.sh (Version 0.05).
    *   Provide a more structured and robust codebase.
    *   Improve the developer experience for future enhancements.
    *   Introduce automated testing capabilities (unit and integration tests).
    *   Maintain or improve the current performance levels of the script.
    *   Ensure compatibility with existing `.env` configurations and Docker setups.

### 3. Functionalities

The vttctl.py application will implement the following core functionalities, mirroring the commands available in vttctl.sh:

#### 3.1 Core Application Management

    *   `start`: Start the FoundryVTT production (and development, if enabled) environment.
    *   `stop`: Stop the FoundryVTT production and development environments.
    *   `restart`: Stop and then start the FoundryVTT environment.
    *   `reload`/`force-reload`: Reload the FoundryVTT application configuration (e.g., PM2 restart).
    *   `status [--json=true]`: Get the current status of the FoundryVTT application, with an option for JSON output.
    *   `logs [--live]`: Display logs for the production environment, with an option for live tailing.
    *   `monitor`: Attach to the PM2 monitor for the application container.
    *   `attach`: Attach to the FoundryVTT application container's shell.

#### 3.2 Version and Build Management

    *   `download <TIMED_URL>`: Download a FoundryVTT zip file from a timed URL.
    *   `extract <VERSION>`: Extract a downloaded FoundryVTT zip file.
    *   `build [--force]`: Build Docker images for available or specified FoundryVTT versions.
    *   `default`: Set or display the default FoundryVTT version to run.

#### 3.3 Backup and Restore Management

    *   `backup`: Create a backup of the FoundryVTT user data.
    *   `restore`: Restore FoundryVTT user data from a chosen backup.
    *   `restoredev`: Restore the latest backup to the development environment.
    *   `generateBackupListing`: (Internal or CLI utility) Generate an HTML index for backups.

#### 3.4 Configuration and Maintenance

    *   `clean [--all]`: Stop and remove Docker containers, with an option to remove user data volumes.
    *   `cleanup [--all]`: Remove old/unused FoundryVTT versions (zips, extracted folders, Docker images).
    *   `fix`: Fix common permission and configuration issues (owner, UPnP setting).
    *   `validate`: Check for system dependencies and initial setup (e.g., `.env` file, required directories).

#### 3.5 Information and Diagnostics

    *   `info`: Display detailed information about the FoundryVTT installation and system environment.
    *   `diag`: Output the `diagnostics.json` content from the FoundryVTT userdata volume.
    *   `userdata [--version]`: (Primarily for internal use by `default`) Get userdata version.
    *   `web`: Get the status from the web container's basic_status endpoint.

#### 3.6 Helper Functions (to be refactored into Python modules/utilities)

    *   Logging functions (`log_begin_msg`, `log_daemon_msg`, etc.): Reimplement with Python's `logging` module, maintaining colored output. This could be part of a `vttctl.utils.logging` module.
    *   Environment variable loading: Use a Python library like `python-dotenv`. Configuration loading and validation could be managed by a `vttctl.services.config_manager` module.
    *   System information gathering (`getIPaddrByGW`, `getReleases`, `isPlatformSupported`, etc.): Could be part of a `vttctl.utils.system` module.
    *   Docker interaction: Use the docker Python SDK. All Docker-related operations should be encapsulated in a `vttctl.services.docker_manager` module.
    *   Shell command execution: Use the `subprocess` module where necessary, prioritizing Python native solutions. Wrappers for these could reside in `vttctl.utils.system`.
    *   Backup and Restore logic: To be encapsulated in a `vttctl.services.backup_manager` module.
    *   FoundryVTT specific operations (download, extract, version management): To be handled by a `vttctl.services.foundry_manager` module.

### 4. Technical Requirements

#### 4.1 Platform: Linux (initially targeting platforms supported by vttctl.sh)

#### 4.2 Programming Language: Python 3 (specific minimum version to be determined, e.g., Python 3.8+)

    Python 3.8+ is recommended to leverage modern features such as assignment expressions (walrus operator) and improved typing support.

#### 4.3 Key Libraries/Frameworks

    *   `click` or `argparse` (or `typer`) for CLI argument parsing.
    *   `python-dotenv` for `.env` file management.
    *   docker SDK for Docker interactions.
    *   `requests` for HTTP calls.
    *   `pytest` for unit and integration testing.
    *   Standard library modules: `os`, `subprocess`, `json`, `shutil`, `datetime`, `re`, `logging`.
    *   (Consider) `rich` for enhanced CLI output (tables, progress bars, markdown rendering).
    *   (Consider) `pydantic` for data validation and settings management, especially for `.env` parsing and command input validation.

#### 4.4 Environment

    *   Must run within a Python virtual environment.
    *   Dependencies managed via requirements.txt.

#### 4.5 Compatibility

    *   Must be compatible with existing Docker setups and volumes used by vttctl.sh.
    *   Must correctly parse and utilize existing `.env` files.
    *   Output for commands like `status --json=true` should maintain the same JSON structure.

#### 4.6 Code Architecture Principles

    *   **SOLID Principles:** The application should adhere to SOLID principles (Single Responsibility, Open/Closed, Liskov Substitution, Interface Segregation, Dependency Inversion) to foster a robust, scalable, and maintainable codebase.
    *   **Separation of Concerns:** Core business logic must be decoupled from the CLI presentation layer. Functions and classes in core modules should be designed for reusability, potentially by other interfaces (e.g., a future web API or different CLI tools).
    *   **Layered Architecture:** Employ a logical layered architecture, for instance:
        *   **Presentation Layer (CLI):** Handles user interaction, command parsing (e.g., using `click`).
        *   **Service Layer (Business Logic):** Orchestrates operations, implements use cases by coordinating with lower layers. Examples: `BackupService`, `FoundryService`, `DockerService`.
        *   **Data/External Interaction Layer:** Interacts with external systems like Docker, the filesystem, HTTP APIs. Examples: `DockerManager`, `FileSystemManager`.
    *   **Modularity:** Code should be organized into logical modules (e.g., `vttctl.cli`, `vttctl.services`, `vttctl.utils`, `vttctl.models`) with well-defined responsibilities and clear interfaces.

### 5. Non-Functional Requirements

#### 5.1 Performance

    *   Execution time for common operations (start, stop, status, backup) should be comparable to or better than the vttctl.sh script.
    *   Resource utilization (CPU, memory) should be efficient.

#### 5.2 Security

    *   Adhere to secure coding practices.
    *   Avoid hardcoding sensitive information; rely on `.env` files.
    *   Validate inputs, especially those used in shell commands, file paths, or API calls.
    *   No new security vulnerabilities should be introduced compared to the bash script.
    *   Regularly update dependencies to patch known vulnerabilities. Consider using tools like `pip-audit` or `safety` during development and CI.
    *   Minimize the use of `subprocess` with `shell=True`. When unavoidable, ensure all parts of the command derived from user input are strictly sanitized to prevent command injection vulnerabilities.

#### 5.3 Usability (CLI)

    *   The CLI should be intuitive and user-friendly.
    *   Command names and arguments should be consistent with vttctl.sh where sensible, or clearly documented if changed for improvement.
    *   Provide clear feedback to the user, including progress indicators for long-running operations (e.g., downloads, backups). Commands performing complex operations should provide step-by-step feedback.
    *   Error messages should be informative and guide the user towards a solution.
    *   Colored output for different message types (info, warning, error, success) should be maintained.
    *   Implement global options like `--verbose` for more detailed diagnostic output and `--quiet` for minimal output, where appropriate.
    *   Integrate with shell autocompletion mechanisms, particularly bash autocomplete, to enhance command discovery and ease of use.

#### 5.4 Maintainability

    *   Code must be modular, with clear separation of concerns (e.g., Docker operations, file operations, configuration management) as outlined in section 4.6.
    *   Follow PEP 8 style guidelines rigorously.
    *   Include comprehensive docstrings for all public modules, classes, and functions.
    *   Include inline comments for complex logic or important design decisions.
    *   Code should be easy to understand, modify, and extend.
    *   Adopt a consistent error handling strategy, potentially using custom exception classes for different categories of errors (e.g., `DockerError`, `ConfigurationError`, `BackupError`).

#### 5.5 Reliability

    *   The application must be robust and handle errors gracefully.
    *   Operations should be idempotent where applicable (e.g., running `start` on an already started server should not cause errors).

#### 5.6 Testability

    *   The codebase must be designed to be easily testable, facilitating dependency injection where appropriate.
    *   Aim for a minimum of 80% unit test coverage for core logic.
    *   Include integration tests for key workflows (e.g., start-stop cycle, backup-restore cycle), focusing on interactions between components.
    *   Mock external dependencies (Docker daemon, network calls, filesystem interactions) extensively in unit tests to ensure isolation and speed.
    *   Consider end-to-end (E2E) tests for the CLI itself, verifying command execution, argument parsing, and output for critical user flows.

#### 5.7 Documentation

    *   Update README.md with new installation and usage instructions for vttctl.py.
    *   Document any changes in behavior or command syntax compared to vttctl.sh.
    *   Document environment variables in README.md and provide examples in `.env.example`.
    *   Maintain a changelog.md.

### 6. User Flows

#### 6.1 First-Time Setup

    1.  User clones the repository.
    2.  User creates and activates a Python virtual environment.
    3.  User installs dependencies from requirements.txt.
    4.  User runs `python vttctl.py validate` (or equivalent).
    5.  System checks dependencies and creates a default `.env` file if missing.
    6.  User configures `.env` file.

#### 6.2 Downloading and Building a New FoundryVTT Version

    1.  User obtains a timed download URL for FoundryVTT.
    2.  User runs `python vttctl.py download "TIMED_URL"`.
    3.  System downloads the zip file.
    4.  System automatically calls the extract function for the downloaded version.
    5.  User runs `python vttctl.py build` (optionally selecting the new version or it being auto-selected).
    6.  System builds the Docker image for the new version.

#### 6.3 Starting the FoundryVTT Server

    1.  User runs `python vttctl.py start`.
    2.  System checks for a default version. If not set, prompts the user or guides them to `python vttctl.py default`.
    3.  System starts the Docker containers using the default (or specified) version.
    4.  System displays status information.

#### 6.4 Creating a Backup

    1.  User runs `python vttctl.py backup`.
    2.  System checks if FoundryVTT is running and a world is active.
    3.  System performs the backup using Docker volume operations.
    4.  System updates backup metadata and listings.
    5.  System confirms backup completion and provides a link/path.

#### 6.5 Restoring a Backup

    1.  User runs `python vttctl.py restore`.
    2.  System lists available backups.
    3.  User selects a backup to restore.
    4.  System stops FoundryVTT (if running).
    5.  System restores data from the selected backup archive.
    6.  System confirms restoration. User may need to run `start` manually.

### 7. User Stories

* As a server administrator, I want to migrate from vttctl.sh to vttctl.py seamlessly, so that I can use my existing `.env` configuration and Docker volumes without changes.
* As a server administrator, I want vttctl.py to have all the same commands and functionalities as vttctl.sh, so that I don't lose any capabilities.
* As a developer, I want the Python codebase to be modular and well-documented, so that I can easily understand, maintain, and extend it.
* As a server administrator, I want to manage FoundryVTT versions (download, extract, build, set default) using vttctl.py, so that I can easily update or switch between FoundryVTT releases.
* As a server administrator, I want to reliably back up and restore my FoundryVTT userdata, so that I can protect against data loss.
* As a server administrator, I want clear and informative status messages and logs, so that I can quickly diagnose any issues.
* As a new user, I want a simple validation command (`vttctl.py validate`) to check if my system has all prerequisites and to help me with initial setup, so that I can get started quickly.
* As a developer, I want comprehensive unit and integration tests, so that I can ensure the reliability of the tool and refactor with confidence.

### 8. Use Cases

#### UC-001: Initialize Environment

    *   **Actor:** Server Administrator
    *   **Description:** Admin runs the validation/setup command for the first time.
    *   **Steps:**
        1.  Admin executes `python vttctl.py validate`.
        2.  System checks for all required command-line tools (e.g., docker, `git`).
        3.  System checks for Python dependencies.
        4.  System checks for the `.env` file; if not found, copies from `.env.example`.
        5.  System creates necessary directories (`backups/FoundryVTT`, downloads).
        6.  System reports status (success or list of missing items).

#### UC-002: Start Default FoundryVTT Server

    *   **Actor:** Server Administrator
    *   **Description:** Admin starts the FoundryVTT server using the configured default version.
    *   **Preconditions:** `.env` is configured, default version is set, Docker image for default version exists.
    *   **Steps:**
        1.  Admin executes `python vttctl.py start`.
        2.  System reads configuration from `.env`.
        3.  System starts Docker Compose services for the production project.
        4.  System performs post-start fixes (e.g., `fixOwner`).
        5.  System displays server info.

#### UC-003: Perform Userdata Backup

    *   **Actor:** Server Administrator
    *   **Description:** Admin creates a backup of the current FoundryVTT userdata.
    *   **Preconditions:** FoundryVTT server is running and a world is active (or can be started).
    *   **Steps:**
        1.  Admin executes `python vttctl.py backup`.
        2.  System gets current running version.
        3.  System creates a tar archive of the `foundryvtt_UserData` Docker volume.
        4.  System stores the archive in the `backups/FoundryVTT` directory with version and date in the filename.
        5.  System updates `metadata.json` and `index.html` for backups.
        6.  System logs success and backup location.

#### UC-004: List Available Docker Images

    *   **Actor:** Server Administrator
    *   **Description:** Admin wants to see which FoundryVTT Docker images are locally built and available.
    *   **Steps:**
        1.  Admin executes `python vttctl.py build` (or a dedicated `python vttctl.py images list`).
        2.  System queries Docker for images tagged appropriately (e.g., `foundryvtt:*`).
        3.  System lists the available image versions.

#### UC-005: Change Default FoundryVTT Version

    *   **Actor:** Server Administrator
    *   **Description:** Admin changes the default FoundryVTT version to be used by `start`.
    *   **Preconditions:** Multiple FoundryVTT Docker images are built.
    *   **Steps:**
        1.  Admin executes `python vttctl.py default`.
        2.  System lists available (built) versions, highlighting the current default.
        3.  Admin selects a new version.
        4.  System validates that the new version is not older than the current userdata version.
        5.  System updates `DEFAULT_VER` in the `.env` file.
        6.  System confirms the change.

### 9. UI/UX Design Specifications (CLI)

#### 9.1 Command Structure

    *   Main command: `python vttctl.py` (or an alias like `vttctl` if set up).
    *   Subcommands: `start`, `stop`, `backup`, `status`, etc.
    *   Options/Flags: e.g., `--json`, `--live`, `--force`.

#### 9.2 Output

    *   Consistent formatting for messages.
    *   Use of colors (via a library like `colorama` or `rich`):
        *   Green for success, positive status.
        *   Yellow for warnings, non-critical issues.
        *   Red for errors, failures.
        *   White/Default for general information, daemon messages.
    *   Progress bars or spinners for long-running tasks (e.g., download, backup, build).
    *   For JSON outputs (e.g., `status --json=true`), ensure the schema is stable. If changes are anticipated, consider versioning the schema or clearly documenting changes.

#### 9.3 Interactivity

    *   Prompts for confirmation for destructive actions (e.g., `clean --all`, `cleanup`).
    *   Interactive selection lists where appropriate (e.g., choosing a version to build/restore/set as default). Provide a numbered list and allow users to input the number. Ensure robust input validation for these selections, handling invalid inputs gracefully.

#### 9.4 Help System

    *   `python vttctl.py --help` should list all available commands and global options.
    *   `python vttctl.py <command> --help` should provide detailed help for that specific command.

### 10. Acceptance Criteria

* **10.1 Feature Parity:** All commands and functionalities present in vttctl.sh (v0.05) are implemented in vttctl.py and produce equivalent results or behavior.
* **10.2 Configuration Compatibility:** vttctl.py correctly reads and utilizes existing `.env` files without requiring manual changes by the user (beyond Python-specific additions if any).
* **10.3 Data Compatibility:** Existing Docker volumes, backup archives, and downloaded FoundryVTT zip files are compatible with vttctl.py.
* **10.4 Performance:** Key operations (start, stop, backup, status) perform at a level comparable to or better than vttctl.sh.
* **10.5 Testing:**
* * Unit test coverage for core logic meets or exceeds 80%.
* * Integration tests cover critical user workflows (e.g., full cycle: download -> extract -> build -> default -> start -> status -> backup -> stop -> restore -> start -> status -> clean).
* * All tests pass in the target environments.
* * Automated tests are integrated into a CI/CD pipeline, if established for the project.
* **10.6 Documentation:**
* * README.md is updated for vttctl.py installation, usage, and dependencies.
* * `.env.example` is accurate and comprehensive.
* * changelog.md reflects the migration and subsequent significant changes.
* * Code includes comprehensive docstrings (following a standard format like reStructuredText or Google style) and meaningful inline comments.
* ***10.7 Usability:**
* ***CLI:** is intuitive, provides clear feedback, and follows conventions outlined in Section 9.
* ***Error handling:** is robust and provides helpful messages, guiding users to resolution.
* ***Bash autocomplete:** for CLI commands and options is implemented and functional.
* **10.8 Dependencies:** All external Python dependencies are listed in `requirements.txt` (or a `pyproject.toml` if using a modern packaging tool like Poetry/PDM).
* **10.9 Validation:** The `validate` command successfully checks system prerequisites (Python version, Docker, etc.) and guides the user for initial setup.
* **10.10 Modularity:** The Python code is well-structured into logical modules/packages adhering to the architectural principles in Section 4.6.
* **10.11 Scalability/Extensibility (New Criterion):** The core logic is designed such that adding new commands or adapting to minor changes in FoundryVTT or its environment can be done with minimal impact on unrelated modules. The architecture supports future enhancements as envisioned.

This PRD will serve as the guiding document for the migration effort. It should be considered a living document and may be updated as the project progresses and new insights are gained.

### 11. Future Considerations (Optional - New Section)

This section outlines potential future enhancements that are out of scope for the initial migration but may influence architectural decisions to ensure long-term viability and extensibility.

* **Web-based User Interface:** A graphical interface for managing FoundryVTT instances. The client-side should be developed using modern, cutting-edge technologies (e.g., a reactive JavaScript framework like Vue.js, React, or Svelte) with a backend potentially built using Flask or FastAPI.
* **REST API:** An API for programmatic control over `vttctl` functionalities, enabling integration with other tools or services.
* **Plugin System:** A mechanism to allow third-party extensions or plugins to add new functionalities or support for different VTT systems.
* **Enhanced Configuration Management:** Support for more complex configuration scenarios beyond `.env` files, perhaps using YAML or a dedicated configuration UI.
* **Multi-instance Management:** Improved support for managing multiple distinct FoundryVTT server instances with separate configurations.
