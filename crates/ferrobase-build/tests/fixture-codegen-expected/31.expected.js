import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import type { HostComponent } from 'react-native';
import type { ViewProps } from 'react-native/Libraries/Components/View/ViewPropTypes';
export interface NativeProps extends ViewProps {
  enabled?: boolean;
  transparent?: boolean;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneKeyboardExtender';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneKeyboardExtender",
  validAttributes: {
    enabled: true,
    transparent: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
