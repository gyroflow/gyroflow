import 'common.just'

KeyStore         := env_var_or_default("KEY_STORE_PATH",  "")
KeyStoreAlias    := env_var_or_default("KEY_STORE_ALIAS", "")
KeyStorePassword := env_var_or_default("KEY_STORE_PASS",  "")

export ANDROID_NDK_HOME := env_var_or_default("ANDROID_NDK_HOME", "D:\\Programy\\Android\\sdk\\ndk\\android-ndk-r27d")
export ANDROID_SDK_ROOT := env_var_or_default("ANDROID_SDK_ROOT", "D:\\Programy\\Android\\sdk\\")
export JAVA_HOME        := env_var_or_default("JAVA_HOME",        "D:\\Programy\\Java\\jdk-20.0.2")
export BUILD_PROFILE    := env_var_or_default("BUILD_PROFILE",    "release") # use "deploy" for final apk

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Dependencies ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

[no-cd]
install-deps:
    #!powershell
    $ProgressPreference = 'SilentlyContinue'
    $ErrorActionPreference = 'Stop'
    mkdir "{{ExtDir}}" -ErrorAction SilentlyContinue
    cd {{ExtDir}}

    $Python = "python";
    if (Get-Command "python.exe" -ErrorAction SilentlyContinue) {
        $Python = "python";
    } elseif (Get-Command "python3.exe" -ErrorAction SilentlyContinue) {
        $Python = "python3";
    } else {
        if (-not (Test-Path -Path "{{ExtDir}}/WPy64-310100b3")) {
            echo "Downloading WinPython"
            wget https://github.com/winpython/winpython/releases/download/6.1.20230227/Winpython64-3.10.10.0dotb3.exe -O "winpython.exe"
            7z x -y winpython.exe
            del winpython.exe
        }
        $Python = resolve-path "{{ExtDir}}\WPy64-310100b3\python-3.10.10.amd64\python.exe"
    }

    cargo install --git https://github.com/rust-mobile/cargo-apk.git cargo-apk
    rustup target add aarch64-linux-android

    # ――――――――――――――――――――――――――――――――――――――――― Qt ――――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "{{QtVersion}}/android_arm64_v8a")) {
        echo "Downloading Qt {{QtVersion}} for Android"
        & $Python -m pip install -U pip aqtinstall===3.2.0
        & $Python -m aqt install-qt windows desktop {{QtVersion}} win64_mingw
        & $Python -m aqt install-qt windows android {{QtVersion}} android_arm64_v8a
    }
    # ――――――――――――――――――――――――――――――――――――――――― Qt ――――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― FFmpeg ――――――――――――――――――――――――――――――――――――――――
    $FFmpeg = "ffmpeg-9.1-android-gpl-lite"
    if (-not (Test-Path -Path "$FFmpeg")) {
        echo "Downloading $FFmpeg"
        Invoke-WebRequest -Uri "https://downloads.sourceforge.net/project/avbuild/android/$FFmpeg.tar.xz" -OutFile "ffmpeg.tar.xz" -MaximumRedirection 5 -UserAgent "wget/1.21"
        7z x -aoa ffmpeg.tar.xz
        del ffmpeg.tar.xz
        7z x -aoa ffmpeg.tar
        del ffmpeg.tar
    }
    # ――――――――――――――――――――――――――――――――――――――― FFmpeg ――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― OpenCV ――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "OpenCV-android-sdk/")) {
        echo "Downloading OpenCV for Android"
        wget "https://github.com/opencv/opencv/releases/download/4.11.0/opencv-4.11.0-android-sdk.zip" -O "opencv.zip"
        7z x -aoa opencv.zip
        del opencv.zip
    }
    # ――――――――――――――――――――――――――――――――――――――― OpenCV ――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― LLVM ――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "{{LLVMPath}}\libclang.dll")) {
        $Arch = "x86_64"
        if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") {
            $Arch = "aarch64";
        }
        echo "Downloading LLVM"
        wget "https://github.com/llvm/llvm-project/releases/download/llvmorg-23.1.7/clang+llvm-23.1.7-$Arch-pc-windows-msvc.tar.xz" -O "llvm.tar.xz"
        7z x -y llvm.tar.xz
        7z x -y llvm.tar
        del "llvm.tar.xz"
        del "llvm.tar"
        mv "clang+llvm-23.1.7-x86_64-pc-windows-msvc" llvm
    }
    # ――――――――――――――――――――――――――――――――――――――― LLVM ――――――――――――――――――――――――――――――――――――――――

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Development ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

#[no-cd]
#run *param:
#    cargo run --release -- {{param}}
#
#[no-cd]
#debug *param:
#    cargo run -- {{param}}

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Deployment ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

[no-cd]
deploy *param:
    #!powershell
    $ErrorActionPreference = 'Stop'

    $ProjectDir = (resolve-path "{{ProjectDir}}").ToString()
    cd $ProjectDir

    $Env:CARGO_TARGET_DIR = "$ProjectDir\target"

    $QT_LIBS = "$ProjectDir\ext\{{QtVersion}}\android_arm64_v8a\lib"
    $Env:Path = "$ProjectDir\ext\{{QtVersion}}\android_arm64_v8a\bin;$ProjectDir\ext\{{QtVersion}}\mingw_64\bin\;$Env:Path"
    $Env:QMAKE = "$ProjectDir\ext\{{QtVersion}}\android_arm64_v8a\bin\qmake.bat"
    $Env:FFMPEG_DIR = "$ProjectDir\ext\ffmpeg-9.1-android-gpl-lite"
    $Env:OPENCV_LINK_LIBS = "opencv_stitching,opencv_calib3d,opencv_features2d,opencv_imgproc,opencv_video,opencv_flann,opencv_core,tegra_hal,tbb,ittnotify,z,kleidicv,kleidicv_hal,kleidicv_thread"
    $Env:OPENCV_LINK_PATHS = "$ProjectDir\ext\OpenCV-android-sdk\sdk\native\staticlibs\arm64-v8a,$ProjectDir\ext\OpenCV-android-sdk\sdk\native\3rdparty\libs\arm64-v8a"
    $Env:OPENCV_INCLUDE_PATHS = "$ProjectDir\ext\OpenCV-android-sdk\sdk\native\jni\include"

    $CLANG_LIB = $Env:LIBCLANG_PATH.replace('\', '/').replace('/bin', '/lib');
    $NDK_REPLACED = $Env:ANDROID_NDK_HOME.replace('\', '/');
    $SDK_REPLACED = $Env:ANDROID_SDK_ROOT.replace('\', '/');
    $PROJECT_DIR_UNIX = $ProjectDir.replace('\', '/');
    $Env:BINDGEN_EXTRA_CLANG_ARGS = "-I$CLANG_LIB/clang/16.0.0/include --sysroot=$NDK_REPLACED/toolchains/llvm/prebuilt/windows-x86_64/sysroot"
    echo $Env:BINDGEN_EXTRA_CLANG_ARGS

    $MinSdk = "26"
    $ReadElf = "$Env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe"
    # Libraries every device at $MinSdk has: the package doesn't bundle them
    $PlatformLibs = "$Env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\sysroot\usr\lib\aarch64-linux-android\$MinSdk"
    Add-Type -AssemblyName System.IO.Compression.FileSystem

    function Get-NeededLibs([string]$Lib) {
        $out = & $ReadElf --dynamic --wide $Lib
        if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on $Lib" }
        $out | Select-String '\(NEEDED\)\s+Shared library: \[(.+)\]' | ForEach-Object { $_.Matches[0].Groups[1].Value }
    }

    # Copies the libraries libgyroflow needs, and the ones they need, from the directories they were linked from.
    # cargo-apk should do it, but it reads the build scripts' rustc-link-search lines from build/<pkg>-<hash>/output,
    # and since Rust 1.100 that file is in build/<pkg>/<hash>/: cargo-apk then only prints
    # 'Shared library "libavcodec.so" not found.', and v1.7.1 shipped without FFmpeg and libmdk.so.
    function Copy-NeededLibs([string]$LibsDir, [string[]]$SearchDirs) {
        $queue = [System.Collections.Generic.Queue[string]]::new()
        $queue.Enqueue("$LibsDir\libgyroflow_arm64-v8a.so")
        while ($queue.Count -gt 0) {
            $lib = $queue.Dequeue()
            foreach ($need in Get-NeededLibs $lib) {
                if ((Test-Path "$LibsDir\$need") -or (Test-Path "$PlatformLibs\$need")) { continue }
                $found = $SearchDirs | ForEach-Object { "$_\$need" } | Where-Object { Test-Path $_ -PathType Leaf } | Select-Object -First 1
                if ($found) {
                    echo "Bundling $found"
                    Copy-Item -Path $found -Destination $LibsDir
                    $queue.Enqueue("$LibsDir\$need")
                }
            }
        }
    }

    # Fails the build when a library in the package needs one that is neither in the package nor on every device
    function Assert-NativeLibsBundled([string]$Archive, [string]$LibPrefix) {
        $dir = Join-Path $Env:TEMP ("gyroflow-libcheck-" + [guid]::NewGuid())
        New-Item -ItemType Directory -Path $dir | Out-Null
        try {
            $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
            try {
                foreach ($e in $zip.Entries) {
                    if ($e.Name -like "*.so" -and $e.FullName -eq "$LibPrefix$($e.Name)") {
                        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($e, "$dir\$($e.Name)")
                    }
                }
            } finally { $zip.Dispose() }
            if (-not (Test-Path "$dir\libgyroflow_arm64-v8a.so")) { throw "$Archive has no ${LibPrefix}libgyroflow_arm64-v8a.so" }
            $missing = foreach ($lib in Get-ChildItem "$dir\*.so") {
                foreach ($need in Get-NeededLibs $lib.FullName) {
                    if (-not (Test-Path "$dir\$need") -and -not (Test-Path "$PlatformLibs\$need")) { "$($lib.Name) needs $need" }
                }
            }
            if ($missing) { throw "$Archive is missing native libraries:`n    " + ($missing -join "`n    ") }
            echo "${Archive}: every native library dependency is bundled"
        } finally {
            Remove-Item -Path $dir -Recurse -Force
        }
    }

    if ("$Env:GITHUB_RUN_NUMBER") {
        $manifest = Join-Path $ProjectDir "_deployment\android\AndroidManifest.xml"
        $runNumber = $Env:GITHUB_RUN_NUMBER
        [System.IO.File]::WriteAllText($manifest, [regex]::Replace([System.IO.File]::ReadAllText($manifest), 'versionCode="\d+"', "versionCode=""$runNumber"""))
    }

    Copy-Item -Path "$QT_LIBS\libQt6Core_arm64-v8a.so"           -Destination "$QT_LIBS\libQt6Core.so"           -ErrorAction SilentlyContinue
    Copy-Item -Path "$QT_LIBS\libQt6Gui_arm64-v8a.so"            -Destination "$QT_LIBS\libQt6Gui.so"            -ErrorAction SilentlyContinue
    Copy-Item -Path "$QT_LIBS\libQt6Widgets_arm64-v8a.so"        -Destination "$QT_LIBS\libQt6Widgets.so"        -ErrorAction SilentlyContinue
    Copy-Item -Path "$QT_LIBS\libQt6Quick_arm64-v8a.so"          -Destination "$QT_LIBS\libQt6Quick.so"          -ErrorAction SilentlyContinue
    Copy-Item -Path "$QT_LIBS\libQt6Qml_arm64-v8a.so"            -Destination "$QT_LIBS\libQt6Qml.so"            -ErrorAction SilentlyContinue
    Copy-Item -Path "$QT_LIBS\libQt6QuickControls2_arm64-v8a.so" -Destination "$QT_LIBS\libQt6QuickControls2.so" -ErrorAction SilentlyContinue

    # Make sure qmlimportscanner finds QtQuick.Effects
    [System.IO.File]::WriteAllText("$ProjectDir\src\ui\components\Modal.qml", [System.IO.File]::ReadAllText("$ProjectDir\src\ui\components\Modal.qml").Replace("`n// import QtQuick.Effects", "`nimport QtQuick.Effects"))

    # Replace [[bin]] with [lib]
    [System.IO.File]::WriteAllText("$ProjectDir\Cargo.toml", [System.IO.File]::ReadAllText("$ProjectDir\Cargo.toml").Replace("[[bin]]", "[lib]`ncrate-type = [""cdylib""]"))

    # Replace gradle version
    [System.IO.File]::WriteAllText("$QT_LIBS\..\src\3rdparty\gradle\gradle\wrapper\gradle-wrapper.properties", [System.IO.File]::ReadAllText("$QT_LIBS\..\src\3rdparty\gradle\gradle\wrapper\gradle-wrapper.properties").Replace("gradle-8.3-bin", "gradle-8.6-bin"))
    [System.IO.File]::WriteAllText("$QT_LIBS\..\src\android\templates\build.gradle", [System.IO.File]::ReadAllText("$QT_LIBS\..\src\android\templates\build.gradle").Replace("7.4.1", "8.4.2"))

    # cargo-apk stages the libraries here and then fails, for any profile but dev, signing its own APK (not used, it has no
    # keystore): its exit code doesn't tell whether the build worked, libgyroflow.so staged by this run does
    $StagedLibs = "$ProjectDir\target\$Env:BUILD_PROFILE\apk\lib"
    if (Test-Path $StagedLibs) { Remove-Item -Path $StagedLibs -Recurse -Force }

    # Without the AI optical flow (ai-optical-flow, GMFlow): it's for desktop GPUs, and its model is downloaded on first use
    cargo apk build --profile $Env:BUILD_PROFILE --no-default-features --features opencv
    $CargoExitCode = $LASTEXITCODE

    # Restore [[bin]]
    [System.IO.File]::WriteAllText("$ProjectDir\Cargo.toml", [System.IO.File]::ReadAllText("$ProjectDir\Cargo.toml").Replace("[lib]`ncrate-type = [""cdylib""]", "[[bin]]"))
    if (-not (Test-Path "$StagedLibs\arm64-v8a\libgyroflow.so")) { throw "cargo apk build failed with exit code $CargoExitCode" }

    mkdir "$ProjectDir\target\android-build" -ErrorAction SilentlyContinue
    mkdir "$ProjectDir\target\android-build\libs" -ErrorAction SilentlyContinue
    Copy-Item -Path "$ProjectDir\target\$Env:BUILD_PROFILE\apk\lib\*" -Destination "$ProjectDir\target\android-build\libs\" -Recurse -Force
    # Copy-Item -Path "$ProjectDir\_deployment\android\src" -Destination "$ProjectDir\target\android-build\" -Recurse -Force
    Copy-Item -Path "$ProjectDir\target\aarch64-linux-android\$Env:BUILD_PROFILE\libffmpeg.so" -Destination "$ProjectDir\target\android-build\libs\arm64-v8a\" -Force
    # Copy-Item -Path "$ProjectDir\target\aarch64-linux-android\$Env:BUILD_PROFILE\libqtav-mediacodec.so" -Destination "$ProjectDir\target\android-build\libs\arm64-v8a\" -Force
    Move-Item -Path "$ProjectDir\target\android-build\libs\arm64-v8a\libgyroflow.so" -Destination "$ProjectDir\target\android-build\libs\arm64-v8a\libgyroflow_arm64-v8a.so" -Force

    $qtlibs = @(
        "libQt6Core_arm64-v8a.so",
        "libQt6Gui_arm64-v8a.so",
        "libQt6LabsFolderListModel_arm64-v8a.so",
        "libQt6Network_arm64-v8a.so",
        "libQt6OpenGL_arm64-v8a.so",
        "libQt6Qml_arm64-v8a.so",
        "libQt6QmlCore_arm64-v8a.so",
        "libQt6QmlLocalStorage_arm64-v8a.so",
        "libQt6QmlModels_arm64-v8a.so",
        "libQt6QmlWorkerScript_arm64-v8a.so",
        "libQt6QmlXmlListModel_arm64-v8a.so",
        "libQt6Quick_arm64-v8a.so",
        "libQt6QuickControls2_arm64-v8a.so",
        "libQt6QuickControls2Impl_arm64-v8a.so",
        "libQt6QuickControls2Material_arm64-v8a.so",
        "libQt6QuickControls2MaterialStyleImpl_arm64-v8a.so",
        "libQt6QuickControls2Basic_arm64-v8a.so",
        "libQt6QuickControls2BasicStyleImpl_arm64-v8a.so",
        "libQt6QuickDialogs2_arm64-v8a.so",
        "libQt6QuickDialogs2QuickImpl_arm64-v8a.so",
        "libQt6QuickDialogs2Utils_arm64-v8a.so",
        "libQt6QuickLayouts_arm64-v8a.so",
        "libQt6QuickParticles_arm64-v8a.so",
        "libQt6QuickShapes_arm64-v8a.so",
        "libQt6QuickTemplates2_arm64-v8a.so",
        "libQt6QuickEffects_arm64-v8a.so",
        "libQt6Sql_arm64-v8a.so",
        "libQt6Svg_arm64-v8a.so",
        "libQt6Widgets_arm64-v8a.so",
        "..\plugins\iconengines\libplugins_iconengines_qsvgicon_arm64-v8a.so",
        "..\plugins\imageformats\libplugins_imageformats_qsvg_arm64-v8a.so",
        "..\plugins\sqldrivers\libplugins_sqldrivers_qsqlite_arm64-v8a.so",
        "..\qml\Qt\labs\folderlistmodel\libqml_Qt_labs_folderlistmodel_qmlfolderlistmodelplugin_arm64-v8a.so",
        "..\qml\QtCore\libqml_QtCore_qtqmlcoreplugin_arm64-v8a.so",
        "..\qml\QtQml\Base\libqml_QtQml_Base_qmlplugin_arm64-v8a.so",
        "..\qml\QtQml\libqml_QtQml_qmlmetaplugin_arm64-v8a.so",
        "..\qml\QtQml\Models\libqml_QtQml_Models_modelsplugin_arm64-v8a.so",
        "..\qml\QtQml\WorkerScript\libqml_QtQml_WorkerScript_workerscriptplugin_arm64-v8a.so",
        "..\qml\QtQml\XmlListModel\libqml_QtQml_XmlListModel_qmlxmllistmodelplugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\Basic\impl\libqml_QtQuick_Controls_Basic_impl_qtquickcontrols2basicstyleimplplugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\Basic\libqml_QtQuick_Controls_Basic_qtquickcontrols2basicstyleplugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\impl\libqml_QtQuick_Controls_impl_qtquickcontrols2implplugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\libqml_QtQuick_Controls_qtquickcontrols2plugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\Material\impl\libqml_QtQuick_Controls_Material_impl_qtquickcontrols2materialstyleimplplugin_arm64-v8a.so",
        "..\qml\QtQuick\Controls\Material\libqml_QtQuick_Controls_Material_qtquickcontrols2materialstyleplugin_arm64-v8a.so",
        "..\qml\QtQuick\Dialogs\libqml_QtQuick_Dialogs_qtquickdialogsplugin_arm64-v8a.so",
        "..\qml\QtQuick\Dialogs\quickimpl\libqml_QtQuick_Dialogs_quickimpl_qtquickdialogs2quickimplplugin_arm64-v8a.so",
        "..\qml\QtQuick\Effects\libqml_QtQuick_Effects_effectsplugin_arm64-v8a.so",
        "..\qml\QtQuick\Layouts\libqml_QtQuick_Layouts_qquicklayoutsplugin_arm64-v8a.so",
        "..\qml\QtQuick\libqml_QtQuick_qtquick2plugin_arm64-v8a.so",
        "..\qml\QtQuick\LocalStorage\libqml_QtQuick_LocalStorage_qmllocalstorageplugin_arm64-v8a.so",
        "..\qml\QtQuick\NativeStyle\libqml_QtQuick_NativeStyle_qtquickcontrols2nativestyleplugin_arm64-v8a.so",
        "..\qml\QtQuick\Particles\libqml_QtQuick_Particles_particlesplugin_arm64-v8a.so",
        "..\qml\QtQuick\Shapes\libqml_QtQuick_Shapes_qmlshapesplugin_arm64-v8a.so",
        "..\qml\QtQuick\Templates\libqml_QtQuick_Templates_qtquicktemplates2plugin_arm64-v8a.so",
        "..\qml\QtQuick\tooling\libqml_QtQuick_tooling_quicktoolingplugin_arm64-v8a.so",
        "..\qml\QtQuick\Window\libqml_QtQuick_Window_quickwindowplugin_arm64-v8a.so"
    );
    foreach ($x in $qtlibs) {
        Copy-Item -Path "$QT_LIBS\$x" -Destination "$ProjectDir\target\android-build\libs\arm64-v8a\" -Force -ErrorAction SilentlyContinue
    }

    # FFmpeg's libav*.so and libmdk.so (qml-video-rs puts it next to libffmpeg.so)
    Copy-NeededLibs "$ProjectDir\target\android-build\libs\arm64-v8a" @("$Env:FFMPEG_DIR\lib\arm64-v8a", "$Env:FFMPEG_DIR\lib", "$ProjectDir\target\aarch64-linux-android\$Env:BUILD_PROFILE")

    # Strip all libs
    . "$Env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-strip.exe" "$ProjectDir\target\android-build\libs\arm64-v8a\*.so"

    # Copy unstripped libgyroflow.so
    Copy-Item -Path "$ProjectDir\target\$Env:BUILD_PROFILE\apk\lib\arm64-v8a\libgyroflow.so" -Destination "$ProjectDir\target\android-build\libs\arm64-v8a\libgyroflow_arm64-v8a.so" -Force

    $androiddeploy = @"
    {
        "description": "",
        "qt": "$PROJECT_DIR_UNIX/ext/{{QtVersion}}/android_arm64_v8a",
        "qtDataDirectory": ".",
        "qtLibExecsDirectory": "libexec",
        "qtLibsDirectory": "lib",
        "qtPluginsDirectory": "plugins",
        "qtQmlDirectory": "qml",
        "sdk": "$SDK_REPLACED",
        "sdkBuildToolsRevision": "36.0.0",
        "ndk": "$NDK_REPLACED",
        "toolchain-prefix": "llvm",
        "tool-prefix": "llvm",
        "ndk-host": "windows-x86_64",
        "architectures": {"arm64-v8a":"aarch64-linux-android"},
        "android-min-sdk-version": "$MinSdk",
        "android-package-source-directory": "$PROJECT_DIR_UNIX/_deployment/android",
        "android-target-sdk-version": "36",
        "qml-importscanner-binary": "$PROJECT_DIR_UNIX/ext/{{QtVersion}}/mingw_64/bin/qmlimportscanner.exe",
        "rcc-binary": "$PROJECT_DIR_UNIX/ext/{{QtVersion}}/mingw_64/bin/rcc.exe",
        "qml-root-path": "$PROJECT_DIR_UNIX/src",
        "stdcpp-path": "$NDK_REPLACED/toolchains/llvm/prebuilt/windows-x86_64/sysroot/usr/lib",
        "qrcFiles": "",
        "application-binary": "gyroflow"
    }
    "@
    $androiddeploy | Out-File -encoding utf8 -FilePath "$ProjectDir\target\android-build\android-deploy.json"

    $ReleaseFlag = ""
    $ApkName = "apk\debug\android-build-debug.apk"
    $GradleApkTask = "assembleDebug"
    $GradleSignArgs = @()
    if ("{{KeyStore}}" -and "{{KeyStoreAlias}}" -and "{{KeyStorePassword}}") {
        $ReleaseFlag = "--release"
        $ApkName = "apk\release\android-build-release.apk"
        $GradleApkTask = "assembleRelease"
        $GradleSignArgs = @(
            "-Pandroid.injected.signing.store.file={{KeyStore}}",
            "-Pandroid.injected.signing.store.password={{KeyStorePassword}}",
            "-Pandroid.injected.signing.key.alias={{KeyStoreAlias}}",
            "-Pandroid.injected.signing.key.password={{KeyStorePassword}}"
        )
    }

    try {
        $deployCmd = "androiddeployqt --input `"$ProjectDir\target\android-build\android-deploy.json`" --output `"$ProjectDir\target\android-build`" --deployment bundled $ReleaseFlag --android-platform android-36 --jdk ${Env:JAVA_HOME}"
        iex "$deployCmd"
        if ($LASTEXITCODE -ne 0) { throw "androiddeployqt (prepare) failed with exit code $LASTEXITCODE" }

        # ~~~ Step 2: Strip unwanted Qt styles/plugins once (no background race) ~~~
        $LibsDir = "$ProjectDir\target\android-build\libs\arm64-v8a"
        $LibsXml = "$ProjectDir\target\android-build\res\values\libs.xml"
        $c = [System.IO.File]::ReadAllText($LibsXml) -replace "<item.+?(Fusion|Imagine|Universal).+?item>", ""
        if ($c.Trim().Length -eq 0) { throw "libs.xml became empty after filtering - aborting to avoid a corrupt build" }
        [System.IO.File]::WriteAllText($LibsXml, $c)
        Remove-Item "$LibsDir\*Universal*" -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*Imagine*"   -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*Fusion*"    -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*Particles*" -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*tooling*"   -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*qgif*"      -ErrorAction SilentlyContinue
        Remove-Item "$LibsDir\*qico*"      -ErrorAction SilentlyContinue

        $Gradlew = "$ProjectDir\target\android-build\gradlew.bat"
        Push-Location "$ProjectDir\target\android-build"
        try {
            & $Gradlew $GradleApkTask @GradleSignArgs
            if ($LASTEXITCODE -ne 0) { throw "gradle $GradleApkTask failed with exit code $LASTEXITCODE" }

            if ("$Env:BUILD_APP_STORE_BUNDLE" -eq "true") {
                & $Gradlew bundleRelease @GradleSignArgs
                if ($LASTEXITCODE -ne 0) { throw "gradle bundleRelease failed with exit code $LASTEXITCODE" }
            }
        } finally {
            Pop-Location
        }
    } finally {
        [System.IO.File]::WriteAllText("$ProjectDir\src\ui\components\Modal.qml", [System.IO.File]::ReadAllText("$ProjectDir\src\ui\components\Modal.qml").Replace("`nimport QtQuick.Effects", "`n// import QtQuick.Effects"))
    }

    New-Item -Type dir "$ProjectDir\_deployment\_binaries\" -ErrorAction SilentlyContinue

    $ApkPath = "$ProjectDir\target\android-build\build\outputs\$ApkName"
    if (-not (Test-Path $ApkPath)) { throw "Expected APK not found at $ApkPath" }
    Assert-NativeLibsBundled $ApkPath "lib/arm64-v8a/"
    Copy-Item -Path $ApkPath -Destination "$ProjectDir\_deployment\_binaries\Gyroflow.apk" -Force

    if ("$Env:BUILD_APP_STORE_BUNDLE" -eq "true") {
        $AabPath = "$ProjectDir\target\android-build\build\outputs\bundle\release\android-build-release.aab"
        if (-not (Test-Path $AabPath)) { throw "Expected AAB not found at $AabPath" }
        Assert-NativeLibsBundled $AabPath "base/lib/arm64-v8a/"
        Copy-Item -Path $AabPath -Destination "$ProjectDir\_deployment\_binaries\Gyroflow.aab" -Force
    }

    if ("{{param}}" -eq "install") {
        adb install "$ProjectDir\_deployment\_binaries\Gyroflow.apk"
        adb logcat -c
        adb shell am start -n xyz.gyroflow/xyz.gyroflow.MainActivity
        adb logcat -s Gyroflow
    }
