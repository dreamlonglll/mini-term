import 'package:material_ui/material_ui.dart';

import 'state/app_controller.dart';
import 'theme/app_theme.dart';
import 'ui/screens/home_screen.dart';
import 'ui/widgets/pairing_confirm_dialog.dart';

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
  static final ThemeData _lightTheme = buildAppTheme(Brightness.light);
  static final ThemeData _darkTheme = buildAppTheme(Brightness.dark);

  late final AppController _controller;
  late final bool _ownsController;

  @override
  void initState() {
    super.initState();
    _ownsController = widget.controller == null;
    _controller = widget.controller ?? AppController();
    final systemLocale = WidgetsBinding.instance.platformDispatcher.locale;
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
    // MaterialApp 仅订阅主题模式变化，绝不随每秒消息流重建顶层 InheritedTheme 与 Navigator。
    return ValueListenableBuilder<ThemeMode>(
      valueListenable: _controller.themeModeNotifier,
      builder: (context, themeMode, child) {
        return MaterialApp(
          title: 'mini-term',
          debugShowCheckedModeBanner: false,
          themeMode: themeMode,
          theme: _lightTheme,
          darkTheme: _darkTheme,
          home: child,
        );
      },
      // 深链配对确认框挂在 home 路由里，经根 Navigator 弹出，盖在任何已推入的页面之上。
      child: PairingConfirmHost(
        controller: _controller,
        child: HomeScreen(controller: _controller),
      ),
    );
  }
}
