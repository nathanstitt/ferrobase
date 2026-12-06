'use client';

import { codegenNativeComponent } from 'react-native';
import type { HostComponent, ViewProps } from 'react-native';
interface NativeProps extends ViewProps {}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSScreenNavigationContainer';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScreenNavigationContainer",
  validAttributes: {}
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
