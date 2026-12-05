/* eslint-disable import-x/no-default-export */

import { codegenNativeComponent, type CodegenTypes, type ColorValue, type ViewProps } from 'react-native';
export interface NativeProps extends ViewProps {
  name: string;
  size: CodegenTypes.Float;
  color?: ColorValue | undefined;
  weight: CodegenTypes.Int32;
  scale: string;
  variableValue: CodegenTypes.Float;
  variableValueMode: string;
  colorRenderingMode: string;
  renderingMode: string;
  colorPrimary?: ColorValue | undefined;
  colorSecondary?: ColorValue | undefined;
  colorTertiary?: ColorValue | undefined;
  effect: string;
  effectRepeat: string;
  effectRepeatCount: CodegenTypes.Int32;
  effectRepeatDelay: CodegenTypes.Float;
  effectSpeed: CodegenTypes.Float;
  effectScope: string;
  effectDirection: string;
  effectVariant: string;
  effectAngle: CodegenTypes.Float;
  effectReversing: boolean;
  effectCumulative: boolean;
  effectInactiveLayers: string;
  effectDrawDirection: string;
  contentTransition: string;
  contentTransitionSpeed: CodegenTypes.Float;
  contentTransitionVariant: string;
  contentTransitionScope: string;
  contentTransitionMagic: boolean;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'ReactNavigationSFSymbolView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "ReactNavigationSFSymbolView",
  validAttributes: {
    name: true,
    size: true,
    color: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    weight: true,
    scale: true,
    variableValue: true,
    variableValueMode: true,
    colorRenderingMode: true,
    renderingMode: true,
    colorPrimary: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    colorSecondary: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    colorTertiary: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    effect: true,
    effectRepeat: true,
    effectRepeatCount: true,
    effectRepeatDelay: true,
    effectSpeed: true,
    effectScope: true,
    effectDirection: true,
    effectVariant: true,
    effectAngle: true,
    effectReversing: true,
    effectCumulative: true,
    effectInactiveLayers: true,
    effectDrawDirection: true,
    contentTransition: true,
    contentTransitionSpeed: true,
    contentTransitionVariant: true,
    contentTransitionScope: true,
    contentTransitionMagic: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
