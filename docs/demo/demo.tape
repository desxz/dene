# VHS tape for the dene undo demo (~20 seconds).
# Story: the agent destroys uncommitted work git cannot restore;
# dene checkpoint + undo brings everything back.
# Record with:  PATH="$PWD/target/release:$PATH" vhs docs/demo/demo.tape
# (dene must be on PATH so the tape types plain `dene` commands.)
# Produces:     docs/demo/demo.gif
# Fallback:     docs/demo/run-demo.sh tells the same story in a terminal.

Output docs/demo/demo.gif

Set FontSize 24
Set Theme "OneDark"
Set Padding 24

Type "cd $(mktemp -d) && git init -q"
Enter
Sleep 200ms

Type@20ms "echo 'good code' > src.txt && git add src.txt && git -c user.name=d -c user.email=d@d commit -qm good"
Enter
Sleep 400ms

Type "echo secret > .env; echo draft > draft.md"
Enter
Sleep 250ms

Type "dene checkpoint create base"
Enter
Sleep 450ms

Type "# the agent goes rogue"
Enter
Sleep 200ms
Type "echo 'BROKEN{{' > src.txt; rm .env draft.md; echo junk > junk.log"
Enter
Sleep 350ms

Type "git status --short"
Enter
Sleep 450ms

Type "git checkout -- src.txt; ls"
Enter
Sleep 450ms

Type "# git can't restore untracked files"
Enter
Sleep 350ms

Type "dene undo base --yes"
Enter
Sleep 450ms

Type "ls; cat .env draft.md src.txt"
Enter
Sleep 700ms
