"""Stream or import audio from a downloadable Google Drive file link."""

from email.message import Message
from email.utils import collapse_rfc2231_value
from pathlib import Path
import re
from tempfile import mkdtemp
from urllib.parse import parse_qs, urlencode, urlsplit

from PySide6.QtCore import QIODevice, QSaveFile, Qt, QUrl
from PySide6.QtNetwork import QNetworkAccessManager, QNetworkReply, QNetworkRequest
from PySide6.QtWidgets import (
    QDialog, QDialogButtonBox, QLabel, QLineEdit, QProgressBar, QVBoxLayout,
)

from plugins.community.google_drive.folders import FolderBrowser, parse_folder_link
from plugins.community.google_drive.stream import DriveStream, is_drive_download


DOWNLOAD_FOLDER = Path.home() / "Music" / "LRCPlus" / "Google Drive"
AUDIO_TYPES = {
    "audio/mpeg": ".mp3", "audio/flac": ".flac", "audio/x-flac": ".flac",
    "audio/mp4": ".m4a", "audio/x-m4a": ".m4a", "audio/aac": ".aac",
    "audio/ogg": ".ogg", "audio/opus": ".opus", "audio/wav": ".wav",
    "audio/x-wav": ".wav", "audio/x-ms-wma": ".wma", "audio/aiff": ".aiff",
    "audio/x-aiff": ".aiff", "audio/x-ape": ".ape",
}


def download_url(link):
    parsed = urlsplit(link.strip())
    if parsed.scheme != "https" or parsed.netloc.lower() != "drive.google.com":
        raise ValueError("Paste an HTTPS Google Drive file link.")
    query = parse_qs(parsed.query)
    file_path = re.fullmatch(r"/file/d/([\w-]+)(?:/(?:view|preview))?/?", parsed.path, re.ASCII)
    file_id = file_path[1] if file_path else ""
    if parsed.path in ("/open", "/uc"):
        file_id = query.get("id", [""])[0]
    if not re.fullmatch(r"[A-Za-z0-9_-]+", file_id):
        raise ValueError("Use the share link for an individual audio file.")
    params = {"id": file_id, "export": "download", "confirm": "t"}
    if query.get("resourcekey"):
        params["resourcekey"] = query["resourcekey"][0]
    return QUrl("https://drive.google.com/uc?" + urlencode(params))


def audio_filename(content_type, disposition):
    mime = content_type.partition(";")[0].strip().lower()
    if mime.startswith("text/") or mime in {"application/json", "application/xhtml+xml"}:
        raise ValueError("Drive returned a web page. Check that the file is shared with anyone with the link and allows downloads.")

    headers = Message()
    try:
        headers["Content-Disposition"] = disposition.decode("utf-8")
    except UnicodeDecodeError:
        headers["Content-Disposition"] = disposition.decode("latin-1")
    name = headers.get_filename() or ""
    for key, value in headers.get_params((), header="Content-Disposition"):
        if key == "filename" and isinstance(value, tuple):
            try:
                name = collapse_rfc2231_value(value, errors="strict") or name
            except UnicodeError:
                continue
            break
    name = re.split(r"[/\\]", name)[-1]
    name = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", name).strip(" .")
    path = Path(name)
    suffix = path.suffix
    if suffix.lower() not in AUDIO_TYPES.values():
        suffix = AUDIO_TYPES.get(mime, "")
    if not suffix:
        raise ValueError("The Drive file must be in a supported audio format.")
    stem = path.stem[:100].rstrip(" .") or "Google Drive audio"
    if re.fullmatch(r"(?i)(CON|PRN|AUX|NUL|COM[0-9¹²³]|LPT[0-9¹²³])", stem.split(".")[0]):
        stem = "_" + stem
    return stem + suffix


class DriveImportDialog(QDialog):
    def __init__(self, api, parent):
        super().__init__(parent)
        self.api = api
        self.network = QNetworkAccessManager(self)
        self.reply = None
        self.file = None
        self.path = None
        self.streaming = False
        self.stream = None

        self.setWindowTitle("Google Drive audio")
        self.resize(470, 0)
        layout = QVBoxLayout(self)
        label = QLabel("Google Drive share link")
        self.link = QLineEdit()
        self.link.setPlaceholderText("Paste a file or folder link")
        label.setBuddy(self.link)
        layout.addWidget(label)
        layout.addWidget(self.link)
        self.folder_browser = FolderBrowser(self.network, set(AUDIO_TYPES.values()), AUDIO_TYPES, self)
        self.folder_browser.hide()
        layout.addWidget(self.folder_browser)
        self.progress = QProgressBar()
        self.progress.hide()
        layout.addWidget(self.progress)
        self.status = QLabel("Share the file or folder with anyone with the link and allow downloads.")
        self.status.setWordWrap(True)
        self.status.setTextFormat(Qt.TextFormat.PlainText)
        layout.addWidget(self.status)
        buttons = QDialogButtonBox(QDialogButtonBox.StandardButton.Close)
        self.stream_button = buttons.addButton("Stream", QDialogButtonBox.ButtonRole.ActionRole)
        self.stream_button.setDefault(True)
        self.stream_button.clicked.connect(lambda: self.start(stream=True))
        self.import_button = buttons.addButton("Add to queue", QDialogButtonBox.ButtonRole.ActionRole)
        self.import_button.clicked.connect(self.start)
        buttons.rejected.connect(self.reject)
        layout.addWidget(buttons)
        self.link.textChanged.connect(self.update_link)
        self.folder_browser.selection_changed.connect(self.update_buttons)

    def update_link(self, text):
        self.folder_browser.set_folder(parse_folder_link(text))
        self.update_buttons()

    def update_buttons(self):
        available = self.folder_browser.folder is None or self.folder_browser.current_link() is not None
        enabled = self.reply is None and available
        self.import_button.setEnabled(enabled)
        self.stream_button.setEnabled(enabled)

    def start(self, *, stream=False):
        if self.reply is not None:
            return
        link = self.link.text()
        if self.folder_browser.folder is not None:
            link = self.folder_browser.current_link()
            if link is None:
                return
        try:
            url = download_url(link)
        except ValueError as error:
            self.status.setText(str(error))
            return

        request = QNetworkRequest(url)
        request.setTransferTimeout(30000)
        request.setAttribute(QNetworkRequest.Attribute.RedirectPolicyAttribute,
                             QNetworkRequest.RedirectPolicy.UserVerifiedRedirectPolicy)
        self.streaming = stream
        if stream:
            # Ask for one byte to inspect the final response without downloading the file.
            request.setRawHeader(b"Range", b"bytes=0-0")
            request.setRawHeader(b"Accept-Encoding", b"identity")
        self.reply = self.network.get(request)
        if stream:
            self.reply.setReadBufferSize(65536)
        self.reply.redirected.connect(self.verify_redirect)
        self.reply.readyRead.connect(self.read_data)
        self.reply.downloadProgress.connect(self.update_progress)
        self.reply.finished.connect(self.finish)
        self.progress.setRange(0, 0)
        self.progress.show()
        self.link.setEnabled(False)
        self.folder_browser.setEnabled(False)
        self.update_buttons()
        self.status.setText("Checking the audio link…" if stream else "Downloading audio…")

    def verify_redirect(self, url):
        if is_drive_download(url.toString(QUrl.ComponentFormattingOption.FullyEncoded)):
            self.reply.redirectAllowed.emit()
        else:
            self.stop("Drive redirected to a sign-in page or an unsupported download location.")

    def update_progress(self, received, total):
        if not self.streaming and total > 0:
            self.progress.setRange(0, 100)
            self.progress.setValue(received * 100 // total)

    def read_data(self):
        reply = self.reply
        if reply is None or not reply.bytesAvailable():
            return
        data = reply.readAll()
        status = reply.attribute(QNetworkRequest.Attribute.HttpStatusCodeAttribute)
        if status != 200 and not (self.streaming and status == 206):
            return
        try:
            if self.file is None:
                name = audio_filename(
                    bytes(reply.rawHeader("Content-Type")).decode("latin-1"),
                    bytes(reply.rawHeader("Content-Disposition")),
                )
                if self.streaming:
                    self.play_reply(reply, name)
                    return
                DOWNLOAD_FOLDER.mkdir(parents=True, exist_ok=True)
                self.path = Path(mkdtemp(dir=DOWNLOAD_FOLDER)) / name
                self.file = QSaveFile(str(self.path), self)
                if not self.file.open(QIODevice.OpenModeFlag.WriteOnly):
                    raise OSError(self.file.errorString())
            if self.file.write(data) != data.size():
                raise OSError(self.file.errorString())
        except (OSError, ValueError) as error:
            self.stop(str(error))

    def play_reply(self, reply, name):
        def header(key):
            return bytes(reply.rawHeader(key)).decode("latin-1")

        content_range = header("Content-Range")
        if reply.attribute(QNetworkRequest.Attribute.HttpStatusCodeAttribute) == 206 and not content_range:
            raise ValueError("Drive returned an invalid audio range.")
        path = Path(name)
        stream = DriveStream(
            reply.url().toString(QUrl.ComponentFormattingOption.FullyEncoded), path.suffix,
            header("Content-Type"), content_range, header("Content-Length"), header("ETag"),
        )
        self.stop("")
        try:
            self.api.play_stream(stream.url, title=path.stem)
        except (RuntimeError, ValueError) as error:
            stream.close()
            self.status.setText(str(error))
        else:
            if self.stream is not None:
                self.stream.close()
            self.stream = stream
            self.accept()

    def finish(self):
        reply = self.reply
        if reply is None:
            return
        if reply.error() != QNetworkReply.NetworkError.NoError:
            status = reply.attribute(QNetworkRequest.Attribute.HttpStatusCodeAttribute)
            if status in {401, 403, 404}:
                self.stop("Drive could not open the file. Check the link and its download permissions.")
            elif status and status not in {200, 206}:
                self.stop(f"The Drive request failed (HTTP {status}).")
            else:
                self.stop("The Drive connection was interrupted. Check your connection and try again.")
            return
        self.read_data()
        if self.reply is None:
            return
        if self.file is None:
            self.stop("Drive returned no audio data.")
            return
        if not self.file.commit():
            self.stop(f"Could not save the audio. {self.file.errorString()}")
            return
        path = self.path
        self.stop("")
        try:
            self.api.import_audio_files([str(path)], add_to_queue=True)
        except (OSError, RuntimeError, ValueError) as error:
            self.status.setText(f"Saved {path}, but could not add it to the queue. {error}")
        else:
            self.status.setText(f"Added {path.name} to the queue.")

    def stop(self, message):
        reply, self.reply = self.reply, None
        if reply is not None:
            if not reply.isFinished():
                reply.abort()
            reply.deleteLater()
        if self.file is not None:
            if self.file.isOpen():
                self.file.cancelWriting()
                self.file.commit()
            self.file.deleteLater()
            self.file = None
        if self.path is not None and not self.path.exists():
            try:
                self.path.parent.rmdir()
            except OSError:
                pass
        self.path = None
        self.progress.hide()
        self.link.setEnabled(True)
        self.folder_browser.setEnabled(True)
        self.update_buttons()
        self.status.setText(message)

    def reject(self):
        self.folder_browser.cancel()
        if self.reply is not None:
            self.stop("Canceled.")
        super().reject()

    def shutdown(self):
        self.reject()
        if self.stream is not None:
            self.stream.close()
            self.stream = None


class GoogleDrivePlugin:
    def on_load(self, context):
        self.api = context.api
        self.window = None
        self.dialog = None
        self.api.on("app_ready", self.on_app_ready)
        self.api.add_menu_action("Plugins", "Google Drive audio…", self.open_dialog)

    def on_app_ready(self, window):
        self.window = window

    def open_dialog(self):
        if self.dialog is None:
            self.dialog = DriveImportDialog(self.api, self.window)
        self.dialog.show()
        self.dialog.raise_()
        self.dialog.activateWindow()

    def on_unload(self, context):
        if self.dialog is not None:
            self.dialog.shutdown()
            self.dialog.deleteLater()
            self.dialog = None


PLUGIN_CLASS = GoogleDrivePlugin
