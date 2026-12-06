import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { DirectEventHandler, Int32, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type OrientationChangeEvent = Readonly<{
  orientation: 'portrait' | 'landscape'
}>;
type RCTModalHostViewNativeProps = Readonly<{
  ...ViewProps,
  animationType?: WithDefault<'none' | 'slide' | 'fade', 'none'>,
  presentationStyle?: WithDefault<'fullScreen' | 'pageSheet' | 'formSheet' | 'overFullScreen', 'fullScreen'>,
  transparent?: WithDefault<boolean, false>,
  statusBarTranslucent?: WithDefault<boolean, false>,
  navigationBarTranslucent?: WithDefault<boolean, false>,
  hardwareAccelerated?: WithDefault<boolean, false>,
  onRequestClose?: ?DirectEventHandler<null>,
  onShow?: ?DirectEventHandler<null>,
  onDismiss?: ?DirectEventHandler<null>,
  visible?: WithDefault<boolean, false>,
  allowSwipeDismissal?: WithDefault<boolean, false>,
  supportedOrientations?: WithDefault<ReadonlyArray<'portrait' | 'portrait-upside-down' | 'landscape' | 'landscape-left' | 'landscape-right'>, 'portrait'>,
  onOrientationChange?: ?DirectEventHandler<OrientationChangeEvent>,
  identifier?: WithDefault<Int32, 0>,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'ModalHostView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "ModalHostView",
  directEventTypes: {
    topRequestClose: {
      registrationName: "onRequestClose"
    },
    topShow: {
      registrationName: "onShow"
    },
    topDismiss: {
      registrationName: "onDismiss"
    },
    topOrientationChange: {
      registrationName: "onOrientationChange"
    }
  },
  validAttributes: {
    animationType: true,
    presentationStyle: true,
    transparent: true,
    statusBarTranslucent: true,
    navigationBarTranslucent: true,
    hardwareAccelerated: true,
    visible: true,
    allowSwipeDismissal: true,
    supportedOrientations: true,
    identifier: true,
    ...ConditionallyIgnoredEventHandlers({
      onRequestClose: true,
      onShow: true,
      onDismiss: true,
      onOrientationChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
