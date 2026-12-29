// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2022 Adrian <adrian.eddy at gmail>

import QtQuick
import QtQuick.Controls as QQC
import QtQuick.Dialogs

import "../Util.js" as Util;

FileDialog {
    id: root;
    property string type: "";
    // In a `Connections` and not in an `onAccepted` handler, because a handler declared where the dialog is used would override one declared here
    Connections {
        target: root;
        function onAccepted(): void { settings.setValue("folder-" + root.type, filesystem.get_folder(root.selectedFile).toString()); }
        // Before `accepted`, so everything that handles it gets the corrected URL
        function onSelectedFileChanged(): void { root.fixTypedFile(); }
    }

    // Qt's own dialog, used when there's no native one, returns a file name typed in it as `QUrl(folder + "/" + name)` in Qt 6.4.
    // That's a path and not a URL: it has no scheme, and its `%`, `?` and `#` are parsed as if it was one
    function fixTypedFile(): void {
        if (!selectedFile.toString().startsWith("/")) return;

        // Qt adds the suffix before the `?` or the `#`, so read the file without it
        const suffix = defaultSuffix;
        defaultSuffix = "";
        const path = decodeURIComponent(selectedFile.toString());
        defaultSuffix = suffix;

        // The name is what follows the folder
        const folderParts = filesystem.url_to_path(currentFolder).split("/").length;
        const name = path.split("/").slice(folderParts).join("/");
        selectedFile = filesystem.get_file_url(currentFolder, name, false);
    }

    function open2(): void {
        const savedFolder = settings.value("folder-" + type, "");
        if (savedFolder) currentFolder = savedFolder;
        open();
    }
}
