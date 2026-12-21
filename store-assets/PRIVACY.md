# CloudBridge Downloader extension privacy

CloudBridge sends captured download links, suggested filenames, referring pages,
the browser user agent and applicable cookies to the CloudBridge desktop app
on this computer at `127.0.0.1:8787`. These details allow the app to request
the file from its source. A captured link can include private query parameters.

The extension examines response headers and media links to offer download
buttons. It stores capture preferences and the last capture error in browser
extension storage. It does not send analytics to the developer.

The desktop app contacts the source website to probe or download files.
The app keeps session headers in memory and can retain URLs, filenames and
save paths in download history and resume files. Clear completed jobs in the
app to remove them from its history. Removing the extension does not remove
downloaded files or the desktop app's history.

Automatic capture and the media overlay can be disabled in the extension popup.
Queue records can also be retained in jobs.json.bak. A successful queue clear
updates both copies. If a storage warning appears, check that the save finishes.
Automatic mirror discovery may contact additional file hosts advertised by the
source. They can see your IP address and requested mirror URL. CloudBridge
omits the browser cookies and referring page on these mirror requests.
Disable discovery in desktop Settings to use the original server only for
automatically captured downloads.

For support, use [CloudBridge issues](https://github.com/avinashdet-debug/cloudbridge/issues).
Keep private links, account details and session information out of public reports.
