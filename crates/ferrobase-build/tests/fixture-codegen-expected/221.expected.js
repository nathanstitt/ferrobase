'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';
type SpacerSize = 'fixed' | 'flexible';
type Placement = 'leading' | 'trailing';
export interface NativeProps extends ViewProps {
  placement?: CT.WithDefault<Placement, 'trailing'>;
  sizing?: CT.WithDefault<SpacerSize, 'flexible'>;
  width?: CT.Float | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSStackHeaderItemSpacerIOS';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSStackHeaderItemSpacerIOS",
  validAttributes: {
    placement: true,
    sizing: true,
    width: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
