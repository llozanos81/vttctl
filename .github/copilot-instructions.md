## General Guidelines
- Follow the coding standards and best practices outlined in this document.
- Always provide clear, concise, and well-documented code.
- Use English as the only main language for comments, documentation, naming of variables, functions, classes, etc., also respond in English.
- Ensure all code is modular, reusable, and maintainable.
- Design Python scripts to be highly modular:
    - Avoid monolithic structures (e.g., like `vttctl.sh`).
    - Break down functionality into smaller, well-defined, and reusable functions, classes, and potentially separate modules.
- Use vttctl.sh as the base for all logic and functionality in python3.
- **Strictly adhere to the Product Requirements Document (PRD) located at `.github/prd_vttctl_python_migration.md` for all development tasks, feature implementations, and modifications. Ensure all generated code and suggestions align with the PRD's specifications.**

## Operator Interaction
- If you need more information to complete a task, ask specific questions to clarify requirements.
- When asked to fix code, first explain the problems found.
- When asked to generate tests, first explain what tests will be create
- When making multiple changes, provide a step-by-step overview first.
- When asked to generate code, first explain the approach and logic that will be used.
- When asked to refactor code, first explain the issues with the current code and how the refactoring will improve it.

## Documentation
- Employ clear and descriptive comments throughout the codebase to explain complex algorithms, design choices, or any non-obvious segments of code.
- For Python-specific documentation of functions and classes (e.g., docstrings), refer to the guidelines in the "Code Style" section.

## Security
- Check the code for vulnerabilities after generating.
- Avoid hardcoding sensitive information like credentials or API keys.
- Use secure coding practices and validate all inputs.

## Environment Variables
- If a .env file exists, use it for local environment variables
- Document any new environment variables in README.md
- Provide example values in .env.example

## Version Control
- Keep commits atomic and focused on single changes
- Follow conventional commit message format
- Update .gitignore for new build artifacts or dependencies

## Code Style
- **General Principles**:
    - Use meaningful and consistent names that clearly reflect the purpose of variables, functions, and classes.
    - Avoid unnecessary abbreviations in naming.
- **Python Specifics**:
    - Follow the PEP 8 style guide rigorously. This includes, but is not limited to:
        - Indentation: 4 spaces per indentation level.
        - Naming Conventions: `snake_case` for functions, methods, and variables; `CamelCase` (CapWords) for classes.
        - Maximum Line Length: Adhere to PEP 8 recommendations (typically 79 characters for code, 72 for docstrings/comments).
        - Imports: Organize imports as per PEP 8 (standard library, then third-party, then local application/library specific).
        - Whitespace: Use whitespace appropriately around operators and after commas to enhance readability.
    - Add type hints (PEP 484) for all new or modified function signatures (parameters and return types) and variable declarations where appropriate.
    - Document all public functions, classes, and methods using standard Python docstrings. Docstrings should clearly describe:
        - The purpose of the function/class/method.
        - Arguments/parameters (name, type, description).
        - Return values (type, description).
        - Any exceptions raised.
    - Use clear and descriptive inline comments to explain complex logic, non-obvious decisions, or important algorithmic steps.
    - Always check for `None` values before calling methods or accessing attributes on objects that might be `None`, to prevent `AttributeError`.
    - Utilize f-strings for string formatting (requires Python 3.6+).

## Data Handling and Type Safety
- Always verify data types before performing operations (especially arithmetic operations)
- Use explicit type conversion for numeric operations: float(), int(), etc.
- Handle string-to-number conversions with try/except blocks to catch ValueError
- For division operations, always check that the divisor is not zero
- When processing data from external sources (files, APIs, user input):
  - Validate and sanitize all inputs
  - Use defensive programming to handle unexpected formats
  - Provide graceful fallbacks for missing or malformed data
- When handling capacity/size values:
  - Ensure they are numeric before arithmetic operations
  - Provide appropriate string representations (like "N/A") when numeric conversion fails
  - Use consistent units and include them in variable names (e.g., size_mib, capacity_tb)

## HTML UI
- Always use modern standards and best practices
- Make any UI simple, elegant, user-friendly and beautiful.
- Use semantic HTML5 elements
- Ensure accessibility standards are met (e.g., ARIA roles, alt text for images)
- Use CSS for styling, avoid inline styles

## Change Logging
- Each time you generate code, add the sumarized changes to changelog.md
- Follow semantic versioning guidelines
- Include date and description of changes

## Testing Requirements
- Include unit tests for new functionality - Maintain minimum 80% code coverage
- Add integration tests for API endpoints

## For Python Projects Only
- Always use a Python 3 virtual environment; create and activate one if it doesn't exist for the project.
- For web applications (e.g., Flask), use commands like `python3 -m <module_name> run` instead of direct script execution like `flask run` to ensure proper module context.
- Maintain a `requirements.txt` file for Python project dependencies and keep it updated