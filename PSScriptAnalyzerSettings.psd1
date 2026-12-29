@{
    ExcludeRules = @(
        # Interactive install and tray scripts talk to the person at the console.
        'PSAvoidUsingWriteHost',
        # Script parameters used inside functions and WinForms event signatures are reported as unused.
        'PSReviewUnusedParameter',
        # Script-local helpers, not exported cmdlets.
        'PSUseShouldProcessForStateChangingFunctions',
        'PSUseSingularNouns'
    )
}
