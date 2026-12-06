import type { ViewProps } from 'react-native';
import type { Double } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
interface NativeProps extends ViewProps {
  // the registry id OneNativeViews returned for a UIView or UIViewController handle
  viewId: Double;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneNativeUIKitHost';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneNativeUIKitHost",
  validAttributes: {
    viewId: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
