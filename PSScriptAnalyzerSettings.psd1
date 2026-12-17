# Settings for `Invoke-ScriptAnalyzer` (see .github/workflows/lint.yml).
@{
    Severity     = @('Error', 'Warning', 'Information')
    ExcludeRules = @(
        # The packaging scripts print progress to the console on purpose.
        'PSAvoidUsingWriteHost'
    )
}
