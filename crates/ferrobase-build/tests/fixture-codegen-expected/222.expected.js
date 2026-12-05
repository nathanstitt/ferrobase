'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';
type StackHeaderSubviewTypeAndroid = 'background' | 'leading' | 'center' | 'trailing';
type StackHeaderSubviewBackgroundCollapseModeAndroid = 'off' | 'parallax';
export interface NativeProps extends ViewProps {
  type?: CT.WithDefault<StackHeaderSubviewTypeAndroid, 'leading'>;
  collapseMode?: CT.WithDefault<StackHeaderSubviewBackgroundCollapseModeAndroid, 'off'>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSStackHeaderSubviewAndroid';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSStackHeaderSubviewAndroid",
  validAttributes: {
    type: true,
    collapseMode: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
