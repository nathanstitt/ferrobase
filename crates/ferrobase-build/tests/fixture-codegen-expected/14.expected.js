import type { ViewProps } from 'react-native';
import type { Double } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
interface NativeProps extends ViewProps {
  value: Double;
  indeterminate: boolean;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneLinuxProgressBar';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxProgressBar",
  validAttributes: {
    value: true,
    indeterminate: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
