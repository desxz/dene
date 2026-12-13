# VHS tape for the dene run demo (~15 seconds).
# Story: a failing agent command trashes the tree when run plain;
# inside dene run the same failure leaves the workspace untouched,
# and a good change still applies after review.
# Record with:  PATH="$PWD/target/release:$PATH" vhs docs/demo/demo.tape
# (dene must be on PATH so the tape types plain `dene` commands.)
# Produces:     docs/demo/demo.gif
# Fallback:     docs/demo/run-demo.sh tells the same story in a terminal.

Output docs/demo/demo.gif

Set FontSize 24
Set Theme "OneDark"
Set Padding 24

Type "cd $(mktemp -d) && echo 'good code' > src.txt"
Enter
Sleep 400ms

Type "# the agent runs a failing migration script"
Enter
Sleep 300ms
Type@20ms "dene run -- sh -c 'echo BROKEN > src.txt; exit 1'"
Enter
Sleep 700ms

Type "cat src.txt"
Enter
Sleep 600ms

Type "# untouched. now a change that works:"
Enter
Sleep 300ms
Type@20ms "dene run --apply -- sh -c 'echo fixed > src.txt'"
Enter
Sleep 700ms

Type "cat src.txt"
Enter
Sleep 800ms
