import 'package:material_ui/material_ui.dart';

import 'state/app_controller.dart';
import 'theme/app_theme.dart';
import 'ui/screens/home_screen.dart';

class MiniTermMobileApp extends StatefulWidget {
  const MiniTermMobileApp({
    super.key,
    this.controller,
  });

  final AppController? controller;

  @override
  State<MiniTermMobileApp> createState() => _MiniTermMobileAppState();
}

class _MiniTermMobileAppState extends State<MiniTermMobileApp> {
  late final AppController _controller;
  late final bool _ownsController;

  @override
  void initState() {
    super.initState();
    _ownsController = widget.controller == null;
    _controller = widget.controller ?? AppController();
    final systemLocale =
        WidgetsBinding.instance.platformDispatcher.locale;
    _controller.init(systemLocale);
  }

  @override
  void dispose() {
    if (_ownsController) {
      _controller.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: _controller,
      builder: (context, _) {
        return MaterialApp(
          title: 'mini-term',
          debugShowCheckedModeBanner: false,
          themeMode: _controller.themeMode,
          theme: buildAppTheme(Brightness.light),
          darkTheme: buildAppTheme(Brightness.dark),
          home: HomeScreen(controller: _controller),
        );
      },
    );
  }
}
