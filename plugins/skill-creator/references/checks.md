# Messages of the check

`error`: the skill would not work, or it would give something away. `warning`: look at it; it can be
right.

| Message | What to do |
|---|---|
| no SKILL.md, header, name, description | Compare with the header in `writing.md`. The folder is named like the skill |
| names a file that is not there | Write the file, or take the sentence out |
| written for Claude Code | The tool does not exist in mycli. The message says what to use |
| looks like a secret | Take it out, also from scripts. Let the user pass it as an argument or in the environment |
| holds ... from the work it was made from | A real secret of the source is in the text. Also as an example it is one: invent another |
| belongs to one job | An address, a date or a path from the work it was made from. Use an argument or a placeholder such as `<host>`. Right as it is if it is the same each time |
| needs medium or full tools | Add the `requires-tier` line it names |
| long | Move details to `references/`, and say in the step when to read them |
| never mentioned | Nobody will read this file. Name it in a step, or delete it |
| not finished | A note to yourself is left. Finish that part or delete the note |
| link | Copy the file into the folder instead |
