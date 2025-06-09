# Copilot-Driven Development Guidelines

## Overview

These guidelines define best practices for using GitHub Copilot in the Python migration project (Bash CLI → Python → future web). The objectives are feature-focused changes, high code quality, and maintainable architecture. All Copilot suggestions must be reviewed by a human and strictly follow these rules. The final product must:

- Run in an Alpine Linux Docker container (multi-arch: x86_64 and arm64)
- Be resource-optimized and secure
- Use proven, actively maintained frameworks
- Be written and documented exclusively in English

## 1. Change Scope and Feature Isolation

1. **Single-Feature Focus**
   - Each Copilot-generated edit must implement only the requested feature or fix.
   - Do not introduce unrelated changes. Limit changes to what the feature requires.

2. **Atomic Commits**
   - Every commit must be atomic (one change/feature per commit).
   - Do not bundle multiple features or unrelated fixes. This ensures clear history and easy rollbacks.

3. **Branch per Feature**
   - Use a separate Git branch for each feature or bug-fix.
   - Merge only after review to keep `main` stable.

4. **No Scope Creep**
   - Avoid extending Copilot prompts beyond the current task.
   - New features or fixes must go in new branches.

## 2. Version Control and Change Logs

### Conventional Commits
- Follow [Conventional Commits](https://www.conventionalcommits.org/) style:
  - **feat:** for new features
  - **fix:** for bug fixes
  - **docs:** for documentation only changes
  - **style:** for formatting, linting, etc.
  - **refactor:** code restructuring without feature or bug changes
  - **test:** adding or updating tests
  - **chore:** other tasks (build scripts, dependencies)

**Examples:**
```
feat: add user authentication module
fix: handle empty input in parse_args
docs: update CLI usage examples
```

### CHANGELOG File
- Maintain `CHANGELOG.md` with entries in **reverse chronological order**.
- Each entry must include the date (`YYYY-MM-DD`) and a brief description.

| Date       | Change Description                                        |
|------------|----------------------------------------------------------|
| 2025-05-30 | Added new `--verbose` flag to CLI parser                 |
| 2025-05-25 | Fixed crash on null input in web handler                 |

---

### Semantic Versioning
- Use `MAJOR.MINOR.PATCH` versioning:
  - **MAJOR**: incompatible API changes
  - **MINOR**: backward-compatible features
  - **PATCH**: backward-compatible bug fixes

## 3. Documentation and Code Style

1. **Docstrings for Public APIs**
   - Every function, class, and module must have a clear docstring in English.
   - Follow PEP 257 and include parameters, return values, and exceptions.

```python
def calculate_area(radius: float) -> float:
    """Calculate the area of a circle.

    Args:
        radius (float): Radius of the circle.

    Returns:
        float: Computed area of the circle.

    Raises:
        ValueError: If `radius` is negative.
    """
    ...
```

2. **Type Annotations**
   - Use Python type hints for all function signatures and class attributes.

3. **PEP 8 Compliance**
   - Indentation: 4 spaces, no tabs
   - Line length ≤ 79 characters (code), ≤ 72 characters (docstrings/comments)
   - Naming: `snake_case` for functions/variables, `PascalCase` for classes
   - Imports: one per line; grouped by standard, third-party, local
   - No trailing whitespace or unused imports
   - Run `flake8` and `black` locally before committing

4. **Pythonic Idioms**
   - Use comprehensions, `with` statements, EAFP, built-ins (`enumerate`, `zip`), etc.
   - Avoid deep nesting; break logic into helpers.
   - Prefer explicit over implicit code.

---

## 4. Error Handling and Validation

1. **Exception Safety**
   - Do not use bare `except:`. Catch specific exceptions or `except Exception:`.
   - Ensure cleanup in `finally` blocks when needed.

2. **Input Validation**
   - Validate CLI args, environment variables, and API inputs before use.
   - Use libraries like `argparse`, Typer, or Click for CLI parsing.

3. **Error Logging**
   - Use Python’s `logging` module for warnings and errors (never use `print` for errors).
   - Include context in log messages.
   - Log sensitive data only if absolutely necessary and never credentials.

---

## 5. Architecture and Modularity

1. **Modular Design**
   - Organize code into small, single-responsibility modules/packages.

2. **Reusability**
   - Refactor common logic into shared utilities instead of duplicating code.

3. **Future-Proof CLI/Web**
   - Implement core logic in plain Python modules.
   - CLI entry point and web controllers must both call the same core layer.

4. **Frameworks and Libraries**
   - CLI: `argparse`, Typer, or Click
   - Web: Flask, Django, or FastAPI
   - Ensure Alpine Linux compatibility and active maintenance.

---

## 6. Testing

1. **Unit Tests**
   - Use `unittest` for every feature/fix. Cover typical and edge cases.
   - Name test files `test_<module>.py`.
   - Maintain at least 80% code coverage.

2. **Test Isolation**
   - Tests must be independent and deterministic.
   - Use `setUp`/`tearDown` or fixtures; mock external dependencies.

3. **Continuous Inclusion**
   - Keep tests in the repository. Run all tests locally before commits.

4. **Integration Tests**
   - Add integration tests for API endpoints and critical workflows.

---

## 7. Deployment and Performance

1. **Docker & Multi-Arch**
   - Use multi-stage `Dockerfile` on Alpine Linux (x86_64 & arm64).
   - List dependencies in `requirements.txt` or `setup.py`.
   - Avoid unnecessary layers and files in the image.

2. **Resource Optimization**
   - Keep the image lean; avoid heavy or unused packages.
   - Use `asyncio` or concurrency if beneficial. Profile and optimize hotspots.
   - Monitor memory and CPU usage in production.

3. **Portability**
   - Rely on cross-platform standard libraries. Avoid OS-specific hacks.

4. **Security**
   - Scan Docker images for vulnerabilities.
   - Do not run containers as root unless required.

---

## 8. UI/UX Considerations

1. **Intuitive CLI**
   - Provide clear `--help` messages, sensible defaults, and subcommands.
   - Ensure error messages are actionable and user-friendly.

2. **Future Web UI**
   - Design RESTful endpoints; use HTML/CSS templates or modern front-end frameworks.
   - Manage configuration via environment variables or settings files.
   - Ensure accessibility (ARIA roles, alt text, keyboard navigation).
   - Use semantic HTML5 elements and external CSS for styling (no inline styles).

---

## 9. Documentation and Maintainability

1. **README and Docs**
   - Update `README.md` with usage examples, configuration instructions, and environment variable documentation.
   - Provide example values in `.env.example`.

2. **Change History**
   - Besides `CHANGELOG.md`, document design decisions in `DEVELOPMENT.md`.

3. **Code Reviews**
   - All Copilot additions require manual review for guideline compliance and test coverage.

4. **Operator Interaction**
   - If more information is needed to complete a task, ask specific questions to clarify requirements.
   - When asked to fix code, first explain the problems found.
   - When asked to generate tests, first explain what tests will be created.
   - When making multiple changes, provide a step-by-step overview first.
   - When asked to generate code, first explain the approach and logic that will be used.
   - When asked to refactor code, first explain the issues with the current code and how the refactoring will improve it.

---

### Appendix: Commit Types (Conventional Commits)

| Type         | Description                                         | Example                                 |
|--------------|-----------------------------------------------------|-----------------------------------------|
| **feat:**    | A new feature for the user                          | `feat: add docker multi-arch support`   |
| **fix:**     | A bug fix                                           | `fix: correct path parsing error`       |
| **docs:**    | Documentation only changes                          | `docs: update CLI usage examples`       |
| **style:**   | Code style changes (formatting, lint fixes)         | `style: apply black formatting`         |
| **refactor:**| Code changes without feature/fix                    | `refactor: simplify parsing logic`      |
| **test:**    | Adding or correcting tests                          | `test: add unit tests for login`        |
| **chore:**   | Other tasks (build scripts, dependencies)           | `chore: update dependencies`            |

Each commit must follow the format and include a brief description.

---

## General Guidelines

- Follow the coding standards and best practices outlined in this document.
- All code, comments, documentation, and communication must be in English.
- Ensure all code is modular, reusable, and maintainable.
- Avoid monolithic structures (e.g., like `vttctl.sh`).
- Break down functionality into smaller, well-defined, and reusable functions, classes, and modules.
- Use `vttctl.sh` as the base for all logic and functionality in Python 3.
- Strictly adhere to the Product Requirements Document (PRD) located at `.github/prd_vttctl_python_migration.md` for all development tasks, feature implementations, and modifications.

---

## Documentation

- Use clear and descriptive comments to explain complex algorithms, design choices, or any non-obvious code.
- For Python-specific documentation of functions and classes, refer to the guidelines in the "Code Style" section.

---

## Security

- Check the code for vulnerabilities after generating.
- Avoid hardcoding sensitive information like credentials or API keys.
- Use secure coding practices and validate all inputs.
- Sanitize and validate all external data.

---

## Environment Variables

- If a `.env` file exists, use it for local environment variables.
- Document any new environment variables in `README.md`.
- Provide example values in `.env.example`.

---

## Version Control

- Keep commits atomic and focused on single changes.
- Follow the conventional commit message format.
- Update `.gitignore` for new build artifacts or dependencies.

---

## Code Style

- Use meaningful and consistent names that clearly reflect the purpose of variables, functions, and classes.
- Avoid unnecessary abbreviations in naming.
- Follow the PEP 8 style guide rigorously:
    - Indentation: 4 spaces per indentation level.
    - Naming Conventions: `snake_case` for functions, methods, and variables; `CamelCase` for classes.
    - Maximum Line Length: 79 characters for code, 72 for docstrings/comments.
    - Imports: Organize as per PEP 8 (standard library, then third-party, then local).
    - Whitespace: Use whitespace appropriately around operators and after commas.
- Add type hints (PEP 484) for all new or modified function signatures and variable declarations.
- Document all public functions, classes, and methods using standard Python docstrings.
- Use clear and descriptive inline comments for complex logic or important decisions.
- Always check for `None` before calling methods or accessing attributes on objects that might be `None`.
- Use f-strings for string formatting (Python 3.6+).

---

## Data Handling and Type Safety

- Always verify data types before performing operations (especially arithmetic).
- Use explicit type conversion for numeric operations: `float()`, `int()`, etc.
- Handle string-to-number conversions with try/except blocks to catch `ValueError`.
- For division operations, always check that the divisor is not zero.
- When processing data from external sources (files, APIs, user input):
    - Validate and sanitize all inputs.
    - Use defensive programming to handle unexpected formats.
    - Provide graceful fallbacks for missing or malformed data.
- When handling capacity/size values:
    - Ensure they are numeric before arithmetic operations.
    - Provide appropriate string representations (like "N/A") when numeric conversion fails.
    - Use consistent units and include them in variable names (e.g., `size_mib`, `capacity_tb`).

---

## HTML UI

- Always use modern standards and best practices.
- Make any UI simple, elegant, user-friendly, and accessible.
- Use semantic HTML5 elements.
- Ensure accessibility standards are met (e.g., ARIA roles, alt text for images, keyboard navigation).
- Use CSS for styling; avoid inline styles.

---

## Change Logging

- Each time you generate code, add a summarized change to `CHANGELOG.md`.
- Follow [Semantic Versioning](https://semver.org/) guidelines.
- Each entry must include the date (`YYYY-MM-DD`), version, and a concise description of the change.
- Ensure the changelog is kept up to date with every commit that modifies functionality.

---

## Testing Requirements

- Include unit tests for all new functionality; maintain at least 80% code coverage.
- Add integration tests for API endpoints and critical workflows.
- Use automated test runners (e.g., `pytest`, `unittest discover`) in CI pipelines.
- Ensure tests are reliable, isolated, and repeatable.
- Mock external dependencies and services in tests to avoid side effects.

---

## For Python Projects Only

- Always use a Python 3 virtual environment; create and activate one if it does not exist.
- For web applications (e.g., Flask), use commands like `python3 -m <module_name> run` instead of direct script execution (e.g., `flask run`) to ensure proper module context.
- Maintain a `requirements.txt` file for Python project dependencies and keep it updated.
- Regularly review and update dependencies to address security vulnerabilities and compatibility issues.
- Use dependency management tools (e.g., `pip-tools`, `pipenv`, or `poetry`) where appropriate for reproducible builds.