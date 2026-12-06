'use client';

import type { HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';
interface NativeProps extends ViewProps {}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSFormSheetContentWrapper';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSFormSheetContentWrapper",
  validAttributes: {}
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
