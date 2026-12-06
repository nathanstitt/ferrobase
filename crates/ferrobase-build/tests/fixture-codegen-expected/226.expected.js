'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
type BottomAccessoryEnvironment = 'regular' | 'inline';
export interface NativeProps extends ViewProps {
  environment?: CT.WithDefault<BottomAccessoryEnvironment, 'regular'>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSTabsBottomAccessoryContent';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSTabsBottomAccessoryContent",
  validAttributes: {
    environment: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
