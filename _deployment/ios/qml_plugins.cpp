#include <QtPlugin>
Q_IMPORT_PLUGIN(QIOSIntegrationPlugin)
Q_IMPORT_PLUGIN(QSvgIconPlugin)
Q_IMPORT_PLUGIN(QSvgPlugin)
Q_IMPORT_PLUGIN(QJpegPlugin)
#if QT_VERSION >= QT_VERSION_CHECK(6, 8, 0) // renamed in Qt 6.8
Q_IMPORT_PLUGIN(QAppleNetworkInformationBackendFactory)
#else
Q_IMPORT_PLUGIN(QSCNetworkReachabilityNetworkInformationBackendFactory)
#endif
Q_IMPORT_PLUGIN(QSecureTransportBackend)

Q_IMPORT_PLUGIN(QtQuick2Plugin)
#if QT_VERSION < QT_VERSION_CHECK(6, 8, 0) // merged into QtQmlPlugin in Qt 6.8
Q_IMPORT_PLUGIN(QtQmlMetaPlugin)
#endif
Q_IMPORT_PLUGIN(QtQmlPlugin)
Q_IMPORT_PLUGIN(QtQmlModelsPlugin)
Q_IMPORT_PLUGIN(QtQmlWorkerScriptPlugin)
Q_IMPORT_PLUGIN(QtQuick_WindowPlugin)
Q_IMPORT_PLUGIN(QtQuickControls2Plugin)
Q_IMPORT_PLUGIN(QtQuickControls2MaterialStylePlugin)
Q_IMPORT_PLUGIN(QtQuickControls2BasicStylePlugin)
Q_IMPORT_PLUGIN(QtQuickTemplates2Plugin)
Q_IMPORT_PLUGIN(QtQuickControls2ImplPlugin)
Q_IMPORT_PLUGIN(QtQuickControls2MaterialStyleImplPlugin)
Q_IMPORT_PLUGIN(QmlShapesPlugin)
Q_IMPORT_PLUGIN(QtQuickControls2BasicStyleImplPlugin)
Q_IMPORT_PLUGIN(QtQuickLayoutsPlugin)
//Q_IMPORT_PLUGIN(QtQmlCorePlugin)
Q_IMPORT_PLUGIN(QtQuickDialogsPlugin)
Q_IMPORT_PLUGIN(QtQuickEffectsPlugin)

// Q_IMPORT_PLUGIN(QIosOptionalPlugin_NSPhotoLibrary)
