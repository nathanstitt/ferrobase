import { codegenNativeComponent } from 'react-native';
import type { HostComponent, ViewProps } from 'react-native';
export interface NativeProps extends ViewProps {}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSScreenFooter';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScreenFooter",
  validAttributes: {}
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
