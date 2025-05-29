#!/bin/bash

# Script to run all unit tests using pytest.
# Pytest handles test discovery, sequential execution,
# colored output, and reporting.

# Ensure the script is run from the project root
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" &> /dev/null && pwd)"
if [ "$PWD" != "$SCRIPT_DIR" ]; then
  echo "Please run this script from the project root directory: $SCRIPT_DIR"
  cd "$SCRIPT_DIR" || exit 1
fi

# Check if virtual environment is activated, if not, try to activate it.
if [ -z "$VIRTUAL_ENV" ]; then
  if [ -d ".venv" ]; then
    echo "Activating virtual environment..."
    source .venv/bin/activate
  else
    echo "Warning: Virtual environment '.venv' not found or not activated."
    echo "Tests might fail or use system-wide Python packages."
  fi
fi

# Check if pytest is installed
if ! command -v pytest &> /dev/null; then
    echo "Error: pytest is not installed or not in PATH."
    echo "Please install dependencies from requirements.txt (pip install -r requirements.txt)"
    exit 1
fi

echo "Running unit tests..."
echo "======================================================================"

# Add the project root to PYTHONPATH so that the 'vttctl' package can be found
export PYTHONPATH="${PYTHONPATH}:$(pwd)"

# Run pytest using python3 -m pytest to ensure it uses the correct environment
# The 'tests' argument tells pytest where to find the tests
python3 -m pytest tests

# Capture the exit code of pytest
exit_code=$?

if [ ${exit_code} -ne 0 ]; then
    echo "======================================================================"
    echo "Some tests failed. Please review the output above."
    echo "======================================================================"
else
    echo "======================================================================"
    echo "All tests passed successfully."
    echo "======================================================================"
fi

exit ${exit_code}
