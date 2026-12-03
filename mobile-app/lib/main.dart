import 'dart:developer' as developer;

import 'package:material_ui/material_ui.dart';

import 'src/app.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  FlutterError.onError = (FlutterErrorDetails details) {
    FlutterError.presentError(details);
    developer.log(
      details.exceptionAsString(),
      name: 'MT_FLUTTER_ERROR',
      error: details.exception,
      stackTrace: details.stack,
    );
  };
  await RustLib.init();
  runApp(const MiniTermMobileApp());
}
