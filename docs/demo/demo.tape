# VHS tape for the dene undo demo (~15 seconds).
# Record with:  vhs docs/demo/demo.tape
# Produces:     docs/demo/demo.gif  (embed in README hero + launch posts)
# Fallback:     docs/demo/run-demo.sh tells the same story in a terminal.

Output docs/demo/demo.gif

Set FontSize 24
Set Theme "OneDark"
Set Padding 24

Type "DENE=$PWD/target/release/dene; mkdir -p /tmp/dene-demo && cd /tmp/dene-demo"
Enter
Sleep 600ms

Type "printf 'good code\\n' > src.txt; printf 'port = 8080\\n' > app.conf"
Enter
Sleep 400ms

Type "$DENE checkpoint create base"
Enter
Sleep 900ms

Type "# the agent goes rogue"
Enter
Sleep 300ms
Type "printf 'BROKEN{{\\n' > src.txt; rm app.conf; echo junk > junk.log"
Enter
Sleep 700ms

Type "$DENE checkpoint status base"
Enter
Sleep 1.2s

Type "$DENE undo base --yes"
Enter
Sleep 900ms

Type "cat src.txt app.conf && ls"
Enter
Sleep 1s
