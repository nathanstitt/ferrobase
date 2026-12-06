import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import type { HostComponent } from 'react-native';
import type { ViewProps } from 'react-native/Libraries/Components/View/ViewPropTypes';
import type { Double, WithDefault } from 'react-native/Libraries/Types/CodegenTypes';
export interface NativeProps extends ViewProps {
  interpolator?: WithDefault<'linear' | 'ios', 'linear'>;
  showOnSwipeUp?: boolean;
  enableSwipeToDismiss?: boolean;
  offset?: Double;
  textInputNativeID?: string;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneKeyboardGestureArea';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneKeyboardGestureArea",
  validAttributes: {
    interpolator: true,
    showOnSwipeUp: true,
    enableSwipeToDismiss: true,
    offset: true,
    textInputNativeID: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
