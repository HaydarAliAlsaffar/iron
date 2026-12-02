# Spike 19: upload_file hand test

A local page for checking Claude's `upload_file` tool by hand in Iron Dev.

## Run it

1. In Terminal: `cd spikes/19-upload && python3 -m http.server 8019 --bind 127.0.0.1`
2. Make a folder for test files, for example `~/Movies/iron-upload-test`, and put a small video in it.
3. In Iron: Agent > Upload Folders > Add Upload Folder..., pick that folder.
4. Open `http://localhost:8019` in Iron and open the sidebar.

## What to try

- Ask: "Upload /Users/<you>/Movies/iron-upload-test/<file> to the clip upload on this page." Use the full path as Agent > Upload Folders shows it: Iron refuses paths that do not start with /, Claude cannot expand ~, and Iron does not follow symlinks (a path through one is refused). Iron asks "Upload <file> to localhost?" Allow. The page shows the name, size and SHA-256. Check the hash in Terminal: `shasum -a 256 <file>`.
- Ask again for the same file: Iron asks again. This page is plain http, so Iron always asks here with Allow and Deny only, even for a folder set to upload without asking.
- Deny: the page shows nothing new.
- Upload Without Asking (01/12/26) needs an https site Ali saved Always allow for (not this page; a session or Any Site grant does not count): on such a site the bar has a third button, "Always allow from <folder> (and folders in it)". Press it: the file uploads and Agent > Upload Folders > Upload Without Asking shows the folder checked. Ask again: no bar, and a note at the top of the window says "Claude uploaded <file> to <field> on <site>". Uncheck the folder in the menu: the next upload asks again. A checkout, sign-in or payment address still asks.
- Ask for a file outside the folder (for example `/Users/<you>/Documents/anything`): refused, no question.
- Ask to upload into the turned-off field or the text field: refused, no question.
- Agent > Upload Folders: try adding your home folder: refused as too broad. Remove the test folder: uploads are refused again.
- The activity log shows the file name and size only, never the folder.
