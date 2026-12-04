"""Browse downloadable audio in a publicly shared Drive folder."""

import json
from pathlib import Path
import re
from urllib.parse import parse_qs, urlencode, urlsplit

from PySide6.QtCore import Qt, Signal, QUrl
from PySide6.QtNetwork import QNetworkReply, QNetworkRequest
from PySide6.QtWidgets import QLabel, QHBoxLayout, QLineEdit, QListWidget, QListWidgetItem, QPushButton, QVBoxLayout, QWidget


FILES_API = "https://www.googleapis.com/drive/v3/files"
DRIVE_ID = re.compile(r"[A-Za-z0-9_-]+")
FOLDER_PATH = re.compile(r"/drive/(?:u/[0-9]+/)?folders/([A-Za-z0-9_-]+)/?")


def parse_folder_link(text):
    try:
        url = urlsplit(text.strip())
    except ValueError:
        return None
    if url.scheme != "https" or url.netloc.lower() != "drive.google.com":
        return None
    match = FOLDER_PATH.fullmatch(url.path)
    if match:
        resource_key = parse_qs(url.query).get("resourcekey", [""])[0]
        if not resource_key or DRIVE_ID.fullmatch(resource_key):
            return match[1], resource_key
    return None


def folder_request(folder, api_key, page_token):
    folder_id, resource_key = folder
    parameters = {
        "q": f"'{folder_id}' in parents and trashed = false",
        "fields": "nextPageToken,files(id,name,mimeType,resourceKey,capabilities(canDownload))",
        "orderBy": "name_natural",
        "pageSize": 100,
        "supportsAllDrives": "true",
        "includeItemsFromAllDrives": "true",
    }
    if page_token:
        parameters["pageToken"] = page_token
    request = QNetworkRequest(QUrl(FILES_API + "?" + urlencode(parameters)))
    request.setRawHeader(b"X-Goog-Api-Key", api_key.encode("ascii"))
    if resource_key:
        request.setRawHeader(b"X-Goog-Drive-Resource-Keys", f"{folder_id}/{resource_key}".encode("ascii"))
    request.setTransferTimeout(30000)
    request.setAttribute(QNetworkRequest.Attribute.RedirectPolicyAttribute,
                         QNetworkRequest.RedirectPolicy.ManualRedirectPolicy)
    return request


class FolderBrowser(QWidget):
    selection_changed = Signal()

    def __init__(self, network, audio_extensions, audio_types, parent):
        super().__init__(parent)
        self.network = network
        self.audio_extensions = audio_extensions
        self.audio_types = audio_types
        self.folder = None
        self.reply = None
        self.page_tokens = set()
        self.file_ids = set()

        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        key_row = QHBoxLayout()
        key_label = QLabel("Drive API key")
        self.key = QLineEdit()
        self.key.setEchoMode(QLineEdit.EchoMode.Password)
        key_label.setBuddy(self.key)
        self.browse_button = QPushButton("List tracks")
        self.browse_button.setAutoDefault(False)
        self.browse_button.clicked.connect(self.browse)
        self.key.returnPressed.connect(self.browse)
        key_row.addWidget(key_label)
        key_row.addWidget(self.key, 1)
        key_row.addWidget(self.browse_button)
        layout.addLayout(key_row)
        self.tracks = QListWidget()
        self.tracks.setAccessibleName("Tracks in Google Drive folder")
        self.tracks.currentItemChanged.connect(lambda *_: self.selection_changed.emit())
        layout.addWidget(self.tracks)
        self.status = QLabel()
        self.status.setWordWrap(True)
        layout.addWidget(self.status)

    def set_folder(self, folder):
        if self.folder == folder:
            return
        self.folder = folder
        self.cancel()
        self.tracks.clear()
        self.status.setText("Enter a Google Cloud API key with the Drive API enabled to list tracks in this shared folder.")
        self.setVisible(folder is not None)

    def current_link(self):
        item = self.tracks.currentItem()
        if self.folder and self.reply is None and item is not None:
            return item.data(Qt.ItemDataRole.UserRole)
        return None

    def browse(self):
        if self.reply is not None or self.folder is None:
            return
        api_key = self.key.text().strip()
        if not DRIVE_ID.fullmatch(api_key):
            self.status.setText("Enter a Google Drive API key to list this folder.")
            self.key.setFocus()
            return
        self.tracks.clear()
        self.file_ids.clear()
        self.page_tokens.clear()
        self.browse_button.setEnabled(False)
        self.key.setEnabled(False)
        self.tracks.setEnabled(False)
        self.status.setText("Listing tracks…")
        self.request_page(api_key)

    def request_page(self, api_key, page_token=""):
        reply = self.network.get(folder_request(self.folder, api_key, page_token))
        self.reply = reply
        reply.finished.connect(lambda: self.receive_page(reply, api_key))

    def receive_page(self, reply, api_key):
        if self.reply is not reply:
            return
        self.reply = None
        status = reply.attribute(QNetworkRequest.Attribute.HttpStatusCodeAttribute)
        data = bytes(reply.readAll())
        network_error = reply.error()
        reply.deleteLater()
        if status != 200 or network_error != QNetworkReply.NetworkError.NoError:
            if status == 400:
                message = "Drive rejected the request. Check that the API key is valid and the Drive API is enabled."
            elif status in {401, 403, 404}:
                message = "Drive could not list this folder. Check its sharing and the API key’s Drive permissions."
            elif status == 429:
                message = "Drive is limiting requests. Try listing the folder again later."
            else:
                message = "Could not list the Drive folder. Check your connection and try again."
            self.finish(message)
            return

        try:
            page = json.loads(data)
            files = page.get("files", [])
            next_page = page.get("nextPageToken", "")
            if not isinstance(files, list) or not isinstance(next_page, str) or next_page in self.page_tokens:
                raise ValueError("Invalid folder listing")
        except (AttributeError, ValueError):
            self.finish("Drive returned an invalid folder listing.")
            return

        for file in files:
            self.add_track(file)
        if next_page:
            self.page_tokens.add(next_page)
            self.request_page(api_key, next_page)
            return

        count = self.tracks.count()
        message = f"Tracks found: {count}" if count else "No downloadable audio files were found in this folder."
        self.finish(message)

    def add_track(self, file):
        if not isinstance(file, dict):
            return
        file_id = file.get("id", "")
        name = file.get("name", "")
        if not isinstance(file_id, str) or not DRIVE_ID.fullmatch(file_id) or file_id in self.file_ids:
            return
        mime = file.get("mimeType", "")
        if not isinstance(name, str) or not name or not isinstance(mime, str) or mime.startswith("application/vnd.google-apps."):
            return
        if Path(name).suffix.lower() not in self.audio_extensions and mime not in self.audio_types:
            return
        capabilities = file.get("capabilities")
        if isinstance(capabilities, dict) and capabilities.get("canDownload") is False:
            return

        url = f"https://drive.google.com/file/d/{file_id}/view"
        resource_key = file.get("resourceKey", "")
        if isinstance(resource_key, str) and DRIVE_ID.fullmatch(resource_key):
            url += "?" + urlencode({"resourcekey": resource_key})
        item = QListWidgetItem(name)
        item.setData(Qt.ItemDataRole.UserRole, url)
        self.tracks.addItem(item)
        self.file_ids.add(file_id)

    def finish(self, message):
        self.browse_button.setEnabled(True)
        self.key.setEnabled(True)
        self.tracks.setEnabled(True)
        self.status.setText(message)
        if self.tracks.count():
            self.tracks.setCurrentRow(0)
        self.selection_changed.emit()

    def cancel(self):
        reply, self.reply = self.reply, None
        if reply is not None:
            reply.abort()
            reply.deleteLater()
            self.finish("Folder listing canceled.")
